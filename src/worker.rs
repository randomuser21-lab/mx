use crate::config::{Config, Vars};
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::{random_id, truncate_slug};
use std::env;
use std::path::{Path, PathBuf};

pub struct SpawnRequest {
    pub name: String,
    pub harness: String,
    pub task: String,
    pub dir: Option<PathBuf>,
    /// OMP only: resume the previous conversation in the worker's session
    /// directory. New workers always start fresh; restart and restore resume.
    pub resume: bool,
    /// OMP only: start a new conversation instead of resuming. Used by
    /// `mx worker restart --fresh`.
    pub fresh: bool,
    /// Preserve the original creation time when restarting.
    pub created: Option<u64>,
    /// Preserve the original orchestrator when restarting.
    pub orchestrator: Option<String>,
    /// Preserve the original parent when restarting.
    pub parent: Option<String>,
    /// Durable Prime identity propagated by restart/restore.
    pub prime_session_file: Option<PathBuf>,
    pub prime_session_id: Option<String>,
    /// Sandbox profile name. `None` falls back to `general.default_sandbox`;
    /// `Some("none")` explicitly disables it.
    pub sandbox: Option<String>,
    /// Requested mx tool policy. `None` means "inherit from the parent"; for
    /// an orchestrator that resolves to every tool.
    pub mx_tools: Option<String>,
}

pub struct Spawned {
    pub agent: Worker,
    pub warnings: Vec<String>,
}

pub fn generate_name() -> String {
    format!("agent-{}", random_id())
}

/// Depth of a registered agent, derived from the `parent` links so it stays
/// correct even for records written before `depth` existed.
pub fn depth_of(root: &Path, name: &str) -> Result<usize, String> {
    let agents = crate::registry::list(root)?;
    let mut depth = 0;
    let mut current = name.to_string();
    // Track visited names, not just self-loops: a legacy or hand-edited
    // record can form a two-node cycle and would otherwise count to the cap.
    let mut seen = std::collections::HashSet::new();
    while seen.insert(current.clone()) {
        let Some(agent) = agents.iter().find(|a| a.name == current) else {
            break;
        };
        if agent.parent.is_empty() {
            break;
        }
        depth += 1;
        current = agent.parent.clone();
    }
    Ok(depth)
}

pub fn session_name(cfg: &Config, slug: &str) -> String {
    format!("{}{}", cfg.general.session_prefix, slug)
}

/// Session slugs must stay unique after truncation, otherwise two distinct
/// agent names silently map to the same tmux session.
pub fn session_slug(name: &str, max: usize) -> String {
    let slug = truncate_slug(name, max);
    let plain = crate::util::slugify(name);
    // Two collisions exist. Truncation is the obvious one. The other is a
    // name that slugify cannot represent at all: it falls back to the
    // literal "agent", so "日本" and "中国" would share one tmux
    // session. Hash only in that degenerate case, never for an accent that
    // folds cleanly ("café" must keep the session "mx-cafe" it has always
    // had, or a restart would orphan its OMP conversation directory).
    let degenerate = plain == "agent" && !name.eq_ignore_ascii_case("agent");
    if degenerate || slug.chars().count() < plain.chars().count() {
        let hash = crate::util::fnv1a(name) as u32;
        format!("{}-{:04x}", slug, (hash >> 16) as u16)
    } else {
        slug
    }
}

pub fn spawn(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    request: SpawnRequest,
) -> Result<Spawned, String> {
    let name = request.name.trim();
    if name.is_empty() {
        return Err("agent name cannot be empty".to_string());
    }
    if name.chars().count() > 48 {
        return Err("agent name is too long (max 48 characters)".to_string());
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | ':' | '/' | '@')))
    {
        return Err(format!(
            "invalid character `{}` in agent name; use letters, digits, space, _ - . : / @",
            bad.escape_default()
        ));
    }
    let slug = session_slug(name, 36);
    let session = session_name(cfg, &slug);
    if !session
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(format!(
            "invalid session name `{}`: use only letters, digits, - and _",
            session
        ));
    }
    // Serialise the check-then-create sequence: two concurrent spawns of the
    // same name would otherwise both pass the duplicate check.
    let _lock = crate::registry::lock(root)?;
    if crate::registry::find(root, name)?.is_some() {
        return Err(format!("worker `{}` already exists", name));
    }
    if let Some(occupant) = crate::registry::list(root)?
        .into_iter()
        .find(|a| a.session == session)
    {
        return Err(format!(
            "session `{}` is already used by `{}`; choose a more distinctive name",
            session, occupant.name
        ));
    }
    if tmux.has_session(&session) {
        return Err(format!(
            "tmux session `{}` already exists but is not tracked; close it or choose another name",
            session
        ));
    }
    let dir = request.dir.unwrap_or_else(|| root.to_path_buf());
    if !dir.is_dir() {
        return Err(format!(
            "working directory does not exist: {}",
            dir.display()
        ));
    }
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("cannot resolve working directory: {}", e))?;
    let harness = cfg.harness(&request.harness).ok_or_else(|| {
        format!(
            "unknown harness `{}` (available: {})",
            request.harness,
            cfg.harnesses
                .iter()
                .map(|h| h.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let task = request.task.trim().to_string();
    // Configured aliases such as `prime-fast` resolve through the same
    // classifier as the built-in name; an exact match skipped identity
    // tracking and resume for every alias.
    let is_prime = is_prime(&harness.name);
    // A record can outlive its transcript (user cleanup, a different agent
    // dir, or a daemon-only fixture). Probe the path, but keep the identity:
    // the file may be materialized between this check and the daemon open.
    // `restore` is the one path that erases identity after a reboot.
    let prime_missing = is_prime
        && request
            .prime_session_file
            .as_ref()
            .is_some_and(|file| !file.is_file());
    let prime_session_file = if is_prime && !prime_missing {
        request.prime_session_file.clone()
    } else {
        None
    };
    let prime_session_id = if is_prime && !prime_missing {
        request.prime_session_id.clone()
    } else {
        None
    };
    let prime_resume = is_prime && prime_session_file.is_some() && !request.fresh && !prime_missing;
    let orchestrator = request
        .orchestrator
        .filter(|o| !o.trim().is_empty())
        .unwrap_or_else(|| orchestrator_session(root, cfg, tmux));
    // `Some("")` is an explicit root: restore and restart pass the saved
    // parent verbatim, and falling back to the environment there turned a
    // root record into a child of the restoring worker, creating a cycle.
    // Only an absent parent means "infer it from the environment".
    let parent = match request.parent {
        Some(p) => p.trim().to_string(),
        // MX_AGENT is the harness-facing identity and can disappear inside a
        // harness subagent. MX_WORKER is set by mx for exactly that case and
        // remains stable, so a grandchild stays under the worker that
        // actually spawned it instead of being reparented to the root.
        None => env::var("MX_AGENT")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .or_else(|| env::var("MX_WORKER").ok().filter(|p| !p.trim().is_empty()))
            .unwrap_or_default(),
    };
    let parent = if parent == name {
        String::new()
    } else {
        parent
    };
    // Depth is only meaningful for agents spawned by another agent; a direct
    // spawn from the orchestrator is depth 0.
    let depth = if parent.is_empty() {
        0
    } else {
        depth_of(root, &parent)? + 1
    };
    if depth > cfg.general.max_depth {
        return Err(format!(
            "agent nesting limit reached (max_depth = {}); ask the orchestrator to spawn this task",
            cfg.general.max_depth
        ));
    }
    // A worker may only narrow the tool policy it inherits. An orchestrator
    // has no parent record, so it starts unrestricted.
    let inherited_tools = if parent.is_empty() {
        crate::policy::ToolPolicy::all()
    } else {
        crate::registry::find(root, &parent)?
            .and_then(|record| record.mx_tools)
            .map(|names| crate::policy::ToolPolicy::from_names(names))
            .unwrap_or_else(crate::policy::ToolPolicy::all)
    };
    let mx_tools = match request.mx_tools.as_deref() {
        Some(spec) => {
            let requested = crate::policy::ToolPolicy::parse(spec)?;
            if !requested.is_subset_of(&inherited_tools) {
                return Err(format!(
                    "tool policy `{}` widens what this worker's parent allows (allowed: {})",
                    spec.trim(),
                    inherited_tools.describe()
                ));
            }
            requested
        }
        None => inherited_tools,
    };
    let brief_text = if cfg.general.brief {
        let base = crate::config::brief(&Vars {
            name,
            task: &task,
            dir: dir.to_str().unwrap_or(""),
            session: &session,
            orchestrator: &orchestrator,
            parent: &parent,
            root: root.to_str().unwrap_or(""),
            brief: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
        });
        if cfg.general.brief_extra.trim().is_empty() {
            base
        } else {
            format!(
                "{}\nAdditional project instructions:\n{}\n",
                base,
                cfg.general.brief_extra.trim()
            )
        }
    } else {
        String::new()
    };
    let mcp = crate::mcpconfig::setup_in(
        root,
        &harness.name,
        name,
        &parent,
        &dir,
        &tmux.socket,
        &mx_tools,
    )?;
    // OMP otherwise stores every conversation of a project in one directory,
    // and --continue would resume whichever worker last wrote there. A
    // dedicated directory isolates this worker from its siblings. It also
    // keeps resume independent of the pane's tmux breadcrumb.
    let mut omp_session_args = Vec::new();
    if is_omp(&harness.name) {
        let session_dir = omp_session_dir(root, &session);
        crate::util::ensure_dir(&session_dir).map_err(|e| {
            format!(
                "cannot create OMP session directory {}: {}",
                session_dir.display(),
                e
            )
        })?;
        omp_session_args.push("--session-dir".to_string());
        omp_session_args.push(session_dir.display().to_string());
        if request.resume && !request.fresh {
            omp_session_args.push("--continue".to_string());
        }
    }
    let command_args = [mcp.args.clone(), omp_session_args].concat();
    let prime_file_text = prime_session_file
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let prime_id_text = prime_session_id.clone().unwrap_or_default();
    if crate::mcpconfig::harness_kind(&harness.name) == "codex" {
        // Codex asks "Trust this folder?" on a directory it has not seen and
        // stops there. The prompt only disappears when the trust entry is in
        // an effective config layer, so the launch owns writing it.
        crate::mcpconfig::write_codex_profile(root, name, &dir)?;
    }
    let vars = Vars {
        name,
        task: &task,
        dir: dir.to_str().unwrap_or(""),
        session: &session,
        orchestrator: &orchestrator,
        parent: &parent,
        root: root.to_str().unwrap_or(""),
        brief: &brief_text,
        // Session options belong before the prompt: OMP stops parsing its
        // flags after the positional message.
        mcp_args: &command_args,
        prime_session_file: &prime_file_text,
        prime_session_id: &prime_id_text,
        home: &crate::util::home_dir()
            .map(|h| h.display().to_string())
            .unwrap_or_default(),
        uid: &crate::sandbox::uid().to_string(),
        runtime: &crate::sandbox::runtime_dir(),
    };
    let command = if prime_resume {
        harness.build_resume_command(&vars)
    } else {
        harness.build_command(&vars)
    };
    // Resolve the sandbox before tmux starts: a bad profile must fail the
    // spawn instead of leaving a half-started session behind.
    let sandbox_name = request
        .sandbox
        .as_deref()
        .map(str::to_string)
        .unwrap_or_else(|| cfg.general.default_sandbox.clone());
    let socket_dir = crate::sandbox::socket_dir(cfg, tmux);
    let wrapped = crate::sandbox::wrap(
        root,
        cfg,
        &sandbox_name,
        &vars,
        socket_dir.as_deref(),
    )?;
    let command = match &wrapped {
        Some(profile) => {
            let binary = cfg
                .sandbox(&profile.name)
                .map(|s| s.command.clone())
                .unwrap_or_else(|| "bwrap".to_string());
            crate::sandbox::wrap_command(&binary, &profile.args, &command)
        }
        None => command,
    };
    let sandbox_name = wrapped
        .as_ref()
        .map(|profile| profile.name.clone())
        .unwrap_or_default();
    let envs = vec![
        ("MX_AGENT".to_string(), name.to_string()),
        // The OMP extension runs in-process and can lose MX_AGENT when the
        // harness starts a child session; MX_WORKER gives it a stable name.
        ("MX_WORKER".to_string(), name.to_string()),
        ("MX_AGENT_SESSION".to_string(), session.clone()),
        ("MX_ORCHESTRATOR".to_string(), orchestrator.clone()),
        ("MX_PROJECT".to_string(), root.display().to_string()),
        ("MX_PARENT".to_string(), parent.clone()),
        ("MX_DEPTH".to_string(), depth.to_string()),
        // Only the OMP extension consumes this: it appends the brief through
        // before_agent_start, which keeps .omp/APPEND_SYSTEM.md visible.
        ("MX_BRIEF".to_string(), brief_text.clone()),
        (
            "MX_BIN".to_string(),
            crate::mcpconfig::mx_binary().display().to_string(),
        ),
        // Keep nested mx calls on the same tmux server as their parent.
        ("MX_TMUX_SOCKET".to_string(), tmux.socket.clone()),
        // The MCP server and the native extensions refuse tools outside this
        // policy, even when a harness passes its own environment through.
        ("MX_TOOLS".to_string(), mx_tools.spec()),
    ];
    tmux.new_session(&session, dir.to_str().unwrap_or(""), &command, &envs)
        .map_err(|e| format!("cannot create tmux session: {}", e))?;

    let mut warnings = Vec::new();
    if cfg.general.status_hint {
        let hint = if orchestrator.is_empty() {
            "  mx | harness session".to_string()
        } else if cfg.general.return_key.trim().is_empty() {
            format!("  mx | return: {}", orchestrator)
        } else {
            format!(
                "  mx | prefix {} returns to {}",
                cfg.general.return_key.trim(),
                orchestrator
            )
        };
        tmux.append_status_hint(&session, &hint);
    }
    if !orchestrator.is_empty() && !cfg.general.return_key.trim().is_empty() {
        if let Err(e) = tmux.bind_return_key(cfg.general.return_key.trim(), &orchestrator) {
            warnings.push(format!("could not bind tmux return key: {}", e));
        }
    }
    let now = crate::util::now_secs();
    // A freshly restarted harness needs the user (or a new prompt); the old
    // `done` status must not survive the restart.
    let status = if task.is_empty() {
        "waiting"
    } else {
        "running"
    };
    let agent = Worker {
        name: name.to_string(),
        harness: harness.name.clone(),
        task,
        dir,
        session,
        created: request.created.unwrap_or(now),
        updated: now,
        status: status.to_string(),
        orchestrator,
        parent,
        depth,
        socket: tmux.socket.clone(),
        prime_session_file,
        prime_session_id,
        sandbox: sandbox_name,
        mx_tools: if mx_tools.is_unrestricted() {
            None
        } else {
            Some(mx_tools.names().iter().map(|n| n.to_string()).collect())
        },
    };
    if let Err(e) = crate::registry::save(root, &agent) {
        let _ = tmux.kill_session(&agent.session);
        return Err(format!("cannot save agent state: {}", e));
    }
    if is_prime && agent.prime_session_id.is_none() {
        let (identity, warning) = discover_prime_identity(root, cfg, harness, &agent);
        if let Some(warning) = warning {
            warnings.push(warning);
        }
        if let Some((session_file, session_id)) = identity {
            let mut agent = agent;
            agent.prime_session_file = Some(session_file);
            agent.prime_session_id = Some(session_id);
            crate::registry::save(root, &agent)?;
            return Ok(Spawned { agent, warnings });
        }
    }
    Ok(Spawned { agent, warnings })
}

/// Poll the shared Prime daemon for the session this worker just created.
/// Discovery is bounded to ten seconds. Ambiguity is not resolved by picking a
/// row: the record stays without identity and a later refresh can retry.
fn discover_prime_identity(
    root: &Path,
    _cfg: &Config,
    harness: &crate::config::Harness,
    agent: &Worker,
) -> (Option<(PathBuf, String)>, Option<String>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshot = crate::prime::snapshot_fresh(harness);
        if let Some(error) = snapshot.error.clone() {
            return (
                None,
                Some(format!(
                    "{} has no recorded Prime session yet: {}",
                    agent.name, error
                )),
            );
        }
        let claimed = claimed_prime_ids(root, &agent.name);
        match snapshot.discover(agent, agent.updated, &claimed) {
            crate::prime::Discovery::Found {
                session_id,
                session_file,
            } => return (Some((session_file, session_id)), None),
            crate::prime::Discovery::Ambiguous => {
                return (
                    None,
                    Some(format!(
                        "{}: several Prime sessions match; refusing to guess",
                        agent.name
                    )),
                )
            }
            crate::prime::Discovery::None => {}
        }
        if std::time::Instant::now() >= deadline {
            return (
                None,
                Some(format!(
                    "{}: Prime session not discovered within 10s; will retry on refresh",
                    agent.name
                )),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Prime ids already owned by other mx records. They must not be assigned to a
/// new worker in the same cwd.
pub fn claimed_prime_ids(root: &Path, exclude: &str) -> std::collections::HashSet<String> {
    let mut claimed = std::collections::HashSet::new();
    if let Ok(workers) = crate::registry::list(root) {
        for worker in workers.iter().filter(|w| w.name != exclude) {
            if let Some(id) = &worker.prime_session_id {
                claimed.insert(id.clone());
            }
            if let Some(file) = &worker.prime_session_file {
                claimed.insert(file.to_string_lossy().to_string());
            }
        }
    }
    claimed
}

/// Passive identity discovery during status refreshes. It only fills records
/// that were left ambiguous at spawn, and never overwrites an existing id.
pub fn adopt_prime_identities(
    root: &Path,
    cfg: &Config,
    workers: &mut [Worker],
    snapshots: &std::collections::HashMap<String, crate::prime::Snapshot>,
) {
    let mut claimed = claimed_prime_ids(root, "");
    for worker in workers.iter() {
        if let Some(id) = &worker.prime_session_id {
            claimed.insert(id.clone());
        }
        if let Some(file) = &worker.prime_session_file {
            claimed.insert(file.to_string_lossy().to_string());
        }
    }
    for worker in workers.iter_mut() {
        if crate::mcpconfig::harness_kind(&worker.harness) != "prime" {
            continue;
        }
        // Each alias can point at a different daemon. Adopting an id from
        // another installation roster would attach the wrong transcript.
        let Some(snapshot) = snapshots.get(&worker.harness) else {
            continue;
        };
        if worker.prime_session_id.is_some() {
            continue;
        }
        // Keep the current record out of the claimed set: it has no identity
        // yet, but a stale file from an older failed attempt may still exist.
        if let Some(existing) = &worker.prime_session_file {
            claimed.remove(&existing.to_string_lossy().to_string());
        }
        if let crate::prime::Discovery::Found {
            session_id,
            session_file,
        } = snapshot.discover(worker, worker.updated, &claimed)
        {
            worker.prime_session_file = Some(session_file.clone());
            worker.prime_session_id = Some(session_id.clone());
            claimed.insert(session_id);
            claimed.insert(session_file.to_string_lossy().to_string());
            let _ = crate::registry::save(root, worker);
        }
    }
    let _ = cfg;
}
pub fn restart(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    name: &str,
    fresh: bool,
) -> Result<Worker, String> {
    restart_with(root, cfg, tmux, name, fresh, None, None)
}

/// Restart a worker, optionally replacing its sandbox or tool policy. An
/// omitted option keeps the recorded value.
pub fn restart_with(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    name: &str,
    fresh: bool,
    sandbox: Option<String>,
    mx_tools: Option<String>,
) -> Result<Worker, String> {
    let _lock = crate::registry::lock(root)?;
    let mut old = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", name))?;
    if let Some(sandbox) = sandbox {
        old.sandbox = if sandbox.trim() == "none" {
            String::new()
        } else {
            sandbox
        };
    }
    if let Some(spec) = mx_tools {
        let policy = crate::policy::ToolPolicy::parse(&spec)?;
        old.mx_tools = if policy.is_unrestricted() {
            None
        } else {
            Some(policy.names().iter().map(|n| n.to_string()).collect())
        };
    }
    if tmux.has_session(&old.session) {
        tmux.kill_session(&old.session)?;
    }
    respawn_record(root, cfg, tmux, &old, true, fresh)
}

/// Directory holding one worker's OMP conversations, keyed by its tmux session
/// name. The prefix and slug are already validated, so the path stays simple.
pub fn omp_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("omp")
        .join("sessions")
        .join(session)
}

/// True when a worker's harness is OMP. Keep this exact rather than matching
/// substrings: a custom harness named `company` must not gain OMP flags.
pub fn is_omp(harness: &str) -> bool {
    crate::mcpconfig::harness_kind(harness) == "omp"
}

/// True when a worker's harness is Prime Agent, including configured aliases
/// such as `prime-fast`. Every path that needs the daemon (spawn discovery,
/// refresh, wait, restore) must use this rather than an exact name match.
pub fn is_prime(harness: &str) -> bool {
    crate::mcpconfig::harness_kind(harness) == "prime"
}

/// Recompute statuses from one tmux snapshot and, when a config is given, the
/// Prime daemon roster. The CLI, the dashboard and the MCP server all call
/// this, so the same record does not read "running" on one surface and
/// "exited" on another.
pub fn refresh_statuses(
    root: &Path,
    cfg: Option<&Config>,
    tmux: &Tmux,
    workers: &mut [Worker],
) -> Option<String> {
    use std::collections::{HashMap, HashSet};
    // One snapshot, indexed once: scanning both vectors for every worker was
    // O(N^2) on each two-second tick.
    let panes = tmux.panes();
    let mut sessions: HashSet<String> = HashSet::new();
    let mut dead: HashMap<String, bool> = HashMap::new();
    for (session, pane) in panes {
        sessions.insert(session.clone());
        // A session is dead only when every pane is dead.
        let entry = dead.entry(session).or_insert(true);
        *entry = *entry && pane.dead;
    }
    // One snapshot per harness: an alias may point at a different daemon
    // than the built-in Prime one, so a single roster reads the wrong one.
    let mut prime_snapshots: HashMap<String, crate::prime::Snapshot> = HashMap::new();
    let mut warning = None;
    if let Some(cfg) = cfg {
        let mut harnesses: Vec<String> = workers
            .iter()
            .filter(|w| is_prime(&w.harness))
            .map(|w| w.harness.clone())
            .collect();
        harnesses.sort();
        harnesses.dedup();
        for name in harnesses {
            let Some(snapshot) = prime_snapshot(cfg, &name, false) else {
                continue;
            };
            if warning.is_none() {
                warning = crate::prime::warning_once(&snapshot);
            }
            prime_snapshots.insert(name, snapshot);
        }
        adopt_prime_identities(root, cfg, workers, &prime_snapshots);
    }
    for worker in workers.iter_mut() {
        let pane_live = sessions.contains(&worker.session)
            && !dead.get(&worker.session).copied().unwrap_or(false);
        if is_prime(&worker.harness)
            && !matches!(worker.status.as_str(), "killed" | "done" | "error")
        {
            if let Some(snapshot) = prime_snapshots
                .get(&worker.harness)
                .filter(|snapshot| snapshot.error.is_none())
            {
                if crate::prime::has_identity(worker) {
                    if let Some(status) = snapshot.status_for(worker, pane_live) {
                        worker.status = status.as_str().to_string();
                        continue;
                    }
                }
            }
        }
        if !sessions.contains(&worker.session) {
            if !matches!(
                worker.status.as_str(),
                "killed" | "done" | "error" | "paused"
            ) {
                worker.status = "exited".to_string();
            }
            continue;
        }
        if dead.get(&worker.session).copied().unwrap_or(false) {
            if !matches!(
                worker.status.as_str(),
                "killed" | "done" | "error" | "paused"
            ) {
                worker.status = "exited".to_string();
            }
        } else if worker.status == "exited" {
            worker.status = "waiting".to_string();
        }
    }
    warning
}


/// Load the Prime roster for a worker's own harness. Two aliases can point
/// at two different daemons, so a single snapshot for the whole project
/// would read (and later stop) the wrong installation.
pub fn prime_snapshot(
    cfg: &Config,
    harness_name: &str,
    fresh: bool,
) -> Option<crate::prime::Snapshot> {
    let harness = cfg.harness(harness_name)?;
    Some(if fresh {
        crate::prime::snapshot_fresh(harness)
    } else {
        crate::prime::snapshot(harness)
    })
}

/// Recreate a worker from its saved record, without touching a live session.
/// Used by restart and by restore after a reboot.
fn respawn_record(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    old: &Worker,
    resume: bool,
    fresh: bool,
) -> Result<Worker, String> {
    // `remove` then `spawn` must not interleave with another registry writer;
    // restart already holds this lock, so the acquisition is reentrant.
    let _lock = crate::registry::lock(root)?;
    // Validate everything before removing the record. Failing afterwards would
    // leave the user with neither a process nor usable metadata.
    if !old.dir.is_dir() {
        return Err(format!(
            "working directory no longer exists: {}",
            old.dir.display()
        ));
    }
    let harness = cfg.harness(&old.harness).ok_or_else(|| {
        format!(
            "harness `{}` is no longer configured; edit .multiplexeur/config.toml",
            old.harness
        )
    })?;
    let prime_resume = !fresh
        && is_prime(&harness.name)
        && old
            .prime_session_file
            .as_ref()
            .is_some_and(|file| file.is_file());
    // spawn refuses duplicate records, so free the slot first.
    crate::registry::remove(root, &old.name)?;
    let result = spawn(
        root,
        cfg,
        tmux,
        SpawnRequest {
            name: old.name.clone(),
            harness: harness.name.clone(),
            // A resumed OMP conversation already contains the original task;
            // sending it again would duplicate the prompt.
            task: if resume && !fresh && (is_omp(&harness.name) || prime_resume) {
                String::new()
            } else {
                old.task.clone()
            },
            dir: Some(old.dir.clone()),
            resume,
            fresh,
            created: Some(old.created),
            orchestrator: Some(old.orchestrator.clone()),
            parent: Some(old.parent.clone()),
            prime_session_file: if prime_resume {
                old.prime_session_file.clone()
            } else {
                None
            },
            prime_session_id: if prime_resume {
                old.prime_session_id.clone()
            } else {
                None
            },
            // Restart and restore keep the recorded restrictions. Go through
            // `spec()` so an empty allowlist becomes `none` instead of the
            // empty string, which every consumer reads as unrestricted.
            sandbox: Some(old.sandbox.clone()),
            mx_tools: old
                .mx_tools
                .as_ref()
                .map(|names| crate::policy::ToolPolicy::from_names(names.iter().cloned()).spec()),
        },
    );
    match result {
        Ok(mut spawned) => {
            // Resume deliberately sends no prompt, but the record must keep
            // the original task so the dashboard and `list --json` remain
            // useful after the restart.
            if spawned.agent.task != old.task {
                spawned.agent.task = old.task.clone();
                crate::registry::save(root, &spawned.agent)?;
            }
            Ok(spawned.agent)
        }
        Err(e) => {
            let _ = crate::registry::save(root, old);
            Err(e)
        }
    }
}

pub struct Restored {
    pub name: String,
    pub result: Result<String, String>,
}

/// Recreate every worker whose tmux session vanished, parents first, so a
/// reboot can be recovered from the state directory alone.
pub fn restore(root: &Path, cfg: &Config, tmux: &Tmux) -> Result<Vec<Restored>, String> {
    let mut workers = crate::registry::list(root)?;
    workers.sort_by_key(|w| w.depth);
    let mut out = Vec::new();
    for worker in workers {
        if tmux.has_session(&worker.session) {
            continue;
        }
        if matches!(worker.status.as_str(), "killed" | "done") {
            continue;
        }
        let result = respawn_record(root, cfg, tmux, &worker, true, false)
            .map(|w| format!("{} ({})", w.name, w.session));
        out.push(Restored {
            name: worker.name,
            result,
        });
    }
    Ok(out)
}

pub fn kill(root: &Path, tmux: &Tmux, name: &str, forget: bool) -> Result<(), String> {
    // The read-check-write sequence must be atomic with respect to a spawn of
    // the same name (and with respect to another kill or status change).
    let _lock = crate::registry::lock(root)?;
    let target = match crate::registry::find(root, name)? {
        Some(worker) => worker,
        // A corrupt state file makes the worker invisible. `--forget` must
        // still be able to clean it up by its derived filename.
        None if forget => {
            crate::registry::remove(root, name)?;
            // Also clean the cursor: the record this worker owned is gone.
            crate::inbox::remove_cursor(root, name)?;
            return Ok(());
        }
        None => return Err(format!("worker `{}` does not exist", name)),
    };
    // Children are separate tmux sessions and separate records. Closing a
    // parent without them would leave orphans that keep running and keep
    // reporting to a worker that no longer exists.
    let mut subtree = descendants(root, name)?;
    subtree.push(target);
    subtree.sort_by_key(|w| std::cmp::Reverse(w.depth));
    // Resolve the Prime roster once for the whole subtree. A shared daemon is
    // queried freshly: kill must not act on an active id cached two seconds
    // ago, especially after a resume changed that id.
    let needs_prime = subtree
        .iter()
        .any(|w| is_prime(&w.harness) && crate::prime::has_identity(w));
    // One fresh snapshot per distinct harness: alias `prime-fast` may point
    // at a different daemon than the built-in `prime`, so selecting the
    // first Prime-like record stopped the wrong installation.
    let mut prime: std::collections::HashMap<String, (crate::config::Harness, crate::prime::Snapshot)> =
        std::collections::HashMap::new();
    if needs_prime {
        let cfg = Config::load(root)?;
        for worker in subtree
            .iter()
            .filter(|w| is_prime(&w.harness) && crate::prime::has_identity(w))
        {
            if prime.contains_key(&worker.harness) {
                continue;
            }
            let harness = cfg.harness(&worker.harness).ok_or_else(|| {
                format!(
                    "Prime harness `{}` is no longer configured",
                    worker.harness
                )
            })?;
            let snapshot = crate::prime::load(harness);
            prime.insert(worker.harness.clone(), (harness.clone(), snapshot));
        }
    }
    for worker in subtree {
        if is_prime(&worker.harness) && crate::prime::has_identity(&worker) {
            let (harness, snapshot) = prime
                .get(&worker.harness)
                .expect("Prime roster loaded for this worker harness");
            if !snapshot.resident_ready {
                let error = snapshot
                    .error
                    .clone()
                    .unwrap_or_else(|| "sessions --json failed".to_string());
                return Err(format!(
                    "cannot resolve {}'s Prime session before stop: {} (pane and record kept)",
                    worker.name, error
                ));
            }
            if let Some(active_id) = snapshot.active_session_id(&worker) {
                // If stop fails, leave both the pane and the record intact so
                // the user can retry instead of losing the only handle on a
                // still-running Prime agent.
                crate::prime::stop(harness, active_id).map_err(|e| {
                    format!(
                        "cannot stop {}'s Prime session: {} (pane and record kept)",
                        worker.name, e
                    )
                })?;
            }
        }
        if tmux.has_session(&worker.session) {
            tmux.kill_session(&worker.session)?;
        }
        if forget {
            crate::registry::remove(root, &worker.name)?;
            // The record is gone, so its inbox cursor would be an orphan:
            // a later worker reusing the name must start from a clean slate.
            crate::inbox::remove_cursor(root, &worker.name)?;
        } else {
            let mut worker = worker;
            worker.status = "killed".to_string();
            worker.updated = crate::util::now_secs();
            crate::registry::save(root, &worker)?;
        }
    }
    Ok(())
}

/// All workers below `name`, deepest first, based on the `parent` links.
pub fn descendants(root: &Path, name: &str) -> Result<Vec<Worker>, String> {
    let all = crate::registry::list(root)?;
    let mut found: Vec<Worker> = Vec::new();
    let mut frontier = vec![name.to_string()];
    let mut guard = 0;
    while let Some(parent) = frontier.pop() {
        guard += 1;
        if guard > 1000 {
            break;
        }
        for worker in &all {
            if worker.parent == parent && !found.iter().any(|w| w.name == worker.name) {
                frontier.push(worker.name.clone());
                found.push(worker.clone());
            }
        }
    }
    found.sort_by_key(|w| std::cmp::Reverse(w.depth));
    Ok(found)
}

/// Wait for workers to finish. Shared by the MCP tool and `mx worker wait`,
/// so both surfaces behave identically.
///
/// A harness that answered keeps its pane alive, so its status never clears on
/// its own; stable terminal output is treated as finished after a short delay.
pub fn wait(
    root: &Path,
    tmux: &Tmux,
    names: Option<Vec<String>>,
    timeout_secs: u64,
) -> Result<String, String> {
    use std::collections::{HashMap, HashSet};
    let timeout = timeout_secs.clamp(1, 120);
    let selected = |w: &Worker| names.as_ref().map(|n| n.contains(&w.name)).unwrap_or(true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
    let mut last_hash: HashMap<String, (u64, std::time::Instant)> = HashMap::new();
    // Waiting on a name that does not exist is a caller mistake, not a
    // reason to report a quiet success after the whole timeout.
    let known = crate::registry::list(root)?;
    // Requested names are validated against each fresh listing inside the
    // loop rather than against this snapshot: a worker spawned by someone
    // else while we wait is legitimate, and only a typo should fail. The
    // grace period keeps a real typo from burning the whole timeout, and an
    // unknown name still fails at the deadline if it never appears.
    let mut unknown: Vec<String> = Vec::new();
    if let Some(requested) = &names {
        for name in requested {
            if !known.iter().any(|w| &w.name == name) {
                unknown.push(name.clone());
            }
        }
    }
    let started = std::time::Instant::now();
    // Only a Prime worker needs the config: a project with a broken config
    // must still be able to wait on its plain tmux workers.
    let wants_prime =
        |w: &Worker| is_prime(&w.harness) && selected(w) && crate::prime::has_identity(w);
    let prime_cfg = if known.iter().any(|w| wants_prime(w)) {
        Some(Config::load(root)?)
    } else {
        None
    };
    // Snapshots are keyed by the worker harness: an alias may point at a
    // different daemon than the built-in `prime`.
    let mut prime_snapshots: HashMap<String, Option<crate::prime::Snapshot>> = HashMap::new();
    if let Some(cfg) = prime_cfg.as_ref() {
        for w in known.iter().filter(|w| wants_prime(w)) {
            prime_snapshots
                .entry(w.harness.clone())
                .or_insert_with(|| prime_snapshot(cfg, &w.harness, false));
        }
    }
    let mut last_prime_state: HashMap<String, (String, std::time::Instant)> = HashMap::new();
    loop {
        let workers = crate::registry::list(root)?;
        if !unknown.is_empty() {
            unknown.retain(|name| !workers.iter().any(|w| &w.name == name));
            if !unknown.is_empty()
                && started.elapsed() >= std::time::Duration::from_secs(2)
            {
                return Err(format!("unknown worker `{}`", unknown.join(", ")));
            }
        }
        let has_prime = workers
            .iter()
            .any(|w| is_prime(&w.harness) && selected(w) && crate::prime::has_identity(w));
        if has_prime {
            if let Some(cfg) = prime_cfg.as_ref() {
                for w in workers
                    .iter()
                    .filter(|w| is_prime(&w.harness) && selected(w) && crate::prime::has_identity(w))
                {
                    prime_snapshots.insert(
                        w.harness.clone(),
                        prime_snapshot(cfg, &w.harness, false),
                    );
                }
            }
        }
        let mut alive = HashSet::new();
        for (session, pane) in tmux.panes() {
            if !pane.dead {
                alive.insert(session);
            }
        }
        let pending: Vec<String> = workers
            .iter()
            .filter(|w| selected(w))
            .filter(|w| {
                if matches!(w.status.as_str(), "done" | "killed" | "error") {
                    return false;
                }
                if is_prime(&w.harness) && crate::prime::has_identity(w) {
                    // A Prime session outlives its client pane. Follow the
                    // daemon row; a saved/archived session is not pending. If
                    // the roster failed, fall back to the pane instead of
                    // declaring the worker finished.
                    return match prime_snapshots.get(&w.harness).and_then(|s| s.as_ref()) {
                        Some(snapshot) if snapshot.error.is_none() => snapshot.row_for(w).is_some(),
                        _ => alive.contains(&w.session),
                    };
                }
                alive.contains(&w.session)
            })
            .map(|w| w.name.clone())
            .collect();
        let mut settled = Vec::new();
        let now = std::time::Instant::now();
        for w in workers.iter().filter(|w| pending.contains(&w.name)) {
            if is_prime(&w.harness) && crate::prime::has_identity(w) {
                let Some(row) = prime_snapshots
                    .get(&w.harness)
                    .and_then(|snapshot| snapshot.as_ref())
                    .and_then(|snapshot| snapshot.row_for(w))
                else {
                    continue;
                };
                let state = format!(
                    "{}:{}:{}",
                    row.activity, row.is_streaming, row.attached_clients
                );
                let idle = matches!(
                    crate::prime::status_for_row(row, alive.contains(&w.session)),
                    crate::prime::PrimeStatus::Waiting | crate::prime::PrimeStatus::Paused
                );
                match last_prime_state.get(&w.name) {
                    Some((previous, since)) if *previous == state && idle => {
                        if now.duration_since(*since) >= std::time::Duration::from_secs(6) {
                            settled.push(w.name.clone());
                        }
                    }
                    _ => {
                        last_prime_state.insert(w.name.clone(), (state, now));
                    }
                }
                continue;
            }
            let hash = tmux
                .capture(&w.session, 40)
                .map(|t| crate::util::fnv1a(&crate::util::sanitize_terminal_text(&t)))
                .unwrap_or(0);
            match last_hash.get(&w.name) {
                Some((h, since)) if *h == hash => {
                    if now.duration_since(*since) >= std::time::Duration::from_secs(6) {
                        settled.push(w.name.clone());
                    }
                }
                _ => {
                    last_hash.insert(w.name.clone(), (hash, now));
                }
            }
        }
        let still_working: Vec<String> = pending
            .iter()
            .filter(|n| !settled.contains(n))
            .cloned()
            .collect();
        // An unresolved name outranks an empty pending set: reporting
        // success while the requested worker still does not exist would
        // hide exactly the typo this check is for.
        let waiting_on_unknown = !unknown.is_empty() && now < deadline;
        if (still_working.is_empty() && !waiting_on_unknown) || now >= deadline {
            if !unknown.is_empty() {
                return Err(format!("unknown worker `{}`", unknown.join(", ")));
            }
            let summary: Vec<String> = workers
                .iter()
                .filter(|w| selected(w))
                .map(|w| {
                    let note = if settled.contains(&w.name) {
                        " (idle)"
                    } else {
                        ""
                    };
                    format!("{}{}={}", w.name, note, w.status_label())
                })
                .collect();
            return Ok(format!(
                "finished: {}. pending: {}. statuses: {}",
                if settled.is_empty() {
                    "none".to_string()
                } else {
                    settled.join(", ")
                },
                if still_working.is_empty() {
                    "none".to_string()
                } else {
                    still_working.join(", ")
                },
                summary.join(", ")
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

pub fn set_status(root: &Path, name: &str, status: &str) -> Result<Worker, String> {
    const ALLOWED: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
    if !ALLOWED.contains(&status) {
        return Err(format!(
            "invalid status `{}` (use {})",
            status,
            ALLOWED.join(", ")
        ));
    }
    let _lock = crate::registry::lock(root)?;
    let mut agent = crate::registry::find(root, name)?
        .ok_or_else(|| format!("agent `{}` does not exist", name))?;
    agent.status = status.to_string();
    agent.updated = crate::util::now_secs();
    crate::registry::save(root, &agent)?;
    Ok(agent)
}

/// Send a prompt to a worker and mark it running as one locked sequence.
///
/// Both the CLI `send` and the MCP `message_worker` tool call this: doing
/// `find` + `send_text` + `save` by hand could resurrect a record that a
/// concurrent kill removed in between.
pub fn send(root: &Path, tmux: &Tmux, name: &str, text: &str) -> Result<Worker, String> {
    if text.trim().is_empty() {
        return Err("message cannot be empty".to_string());
    }
    let _lock = crate::registry::lock(root)?;
    let mut agent = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", name))?;
    if !tmux.session_live(&agent.session) {
        return Err(format!("worker `{}` is not running", agent.name));
    }
    tmux.send_text(&agent.session, text)?;
    agent.status = "running".to_string();
    agent.updated = crate::util::now_secs();
    crate::registry::save(root, &agent)?;
    Ok(agent)
}

pub fn orchestrator_session(root: &Path, cfg: &Config, tmux: &Tmux) -> String {
    if !cfg.general.orchestrator_session.trim().is_empty() {
        return cfg.general.orchestrator_session.trim().to_string();
    }
    orchestrator_from_env_or_tmux(root, tmux)
}

pub fn orchestrator_session_for_tui(tmux: &Tmux, root: &Path) -> String {
    if let Ok(cfg) = Config::load(root) {
        if !cfg.general.orchestrator_session.trim().is_empty() {
            return cfg.general.orchestrator_session.trim().to_string();
        }
    }
    orchestrator_from_env_or_tmux(root, tmux)
}

/// The fallbacks both a spawn and the dashboard share.
fn orchestrator_from_env_or_tmux(root: &Path, tmux: &Tmux) -> String {
    // An agent's env carries the orchestrator it was started from. It is more
    // reliable than the current tmux client session, which is whatever the
    // user happens to be looking at (often the dashboard).
    if let Ok(v) = env::var("MX_ORCHESTRATOR") {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    // `display-message -p '#S'` without an attached client returns the most
    // recently created session: the first worker, from the second spawn on.
    // Recording that as the orchestrator made every later worker a child of
    // its sibling, so only a session mx does not manage may answer here.
    if crate::tmux::inside_tmux() {
        let current = tmux.current_session().unwrap_or_default();
        if !current.is_empty() && !is_agent_session(root, &current) {
            return current;
        }
    }
    // Outside tmux, `display-message` has no client. With a single session,
    // that session is the obvious home; with several, ask the config instead
    // of guessing.
    unmanaged_session(tmux, root)
}

fn is_agent_session(root: &Path, session: &str) -> bool {
    crate::registry::list(root)
        .map(|agents| agents.iter().any(|a| a.session == session))
        .unwrap_or(false)
}

fn unmanaged_session(tmux: &Tmux, root: &Path) -> String {
    let prefix = Config::load(root)
        .map(|c| c.general.session_prefix)
        .unwrap_or_else(|_| "mx-".to_string());
    let known: Vec<String> = crate::registry::list(root)
        .map(|agents| agents.into_iter().map(|a| a.session).collect())
        .unwrap_or_default();
    let mut candidates: Vec<String> = tmux
        .sessions()
        .into_iter()
        .map(|s| s.name)
        .filter(|name| !name.starts_with(&prefix) && !known.iter().any(|k| k == name))
        .collect();
    if candidates.len() == 1 {
        candidates.remove(0)
    } else {
        String::new()
    }
}
