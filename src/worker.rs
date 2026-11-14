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
    /// Shared objective slug this worker belongs to. Empty means none.
    pub objective: String,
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

/// Resolve the tmux server a worker actually lives on. Only `open` used to do
/// this, so kill/restart/restore/send/wait looked on the current project
/// server and reported pre-migration workers as gone.
pub fn tmux_for(worker: &Worker) -> Tmux {
    Tmux::for_record(&worker.socket)
}

/// Statuses that must not be overwritten by a refresh or counted as pending.
pub fn is_terminal_status(status: &str) -> bool {
    matches!(status, "killed" | "done" | "error" | "paused")
}

/// Terminal statuses plus the synthesized `exited` state.
pub fn is_finished_status(status: &str) -> bool {
    is_terminal_status(status) || status == "exited"
}

fn inherited_tools(root: &Path, parent: &str) -> Result<crate::policy::ToolPolicy, String> {
    if parent.is_empty() {
        return Ok(crate::policy::ToolPolicy::all());
    }
    Ok(crate::registry::find(root, parent)?
        .and_then(|record| record.mx_tools)
        .map(crate::policy::ToolPolicy::from_names)
        .unwrap_or_else(crate::policy::ToolPolicy::all))
}

fn policy_for_record(worker: &Worker) -> crate::policy::ToolPolicy {
    worker
        .mx_tools
        .as_ref()
        .map(|names| crate::policy::ToolPolicy::from_names(names.iter().cloned()))
        .unwrap_or_else(crate::policy::ToolPolicy::all)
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
    let lock = crate::registry::lock(root)?;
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
    let inherited_tools = inherited_tools(root, &parent)?;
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
    // The objective is a slug in the record and a document in the brief. Read
    // it once here: `config::brief` is a pure function, and the file may not
    // exist yet when a parent names an objective it has not written down.
    let objective_slug = crate::objective::slug(&request.objective);
    let objective_slug = if request.objective.trim().is_empty() {
        String::new()
    } else {
        objective_slug
    };
    let objective_doc = if objective_slug.is_empty() {
        String::new()
    } else {
        crate::objective::read(root, &objective_slug).unwrap_or_default()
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
            objective: &objective_slug,
            objective_text: &objective_doc,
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
        objective: &objective_slug,
        objective_text: &objective_doc,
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
    // Clear any leftover self-report before the sandbox resolves: a stale
    // channel from an earlier worker with this name must not be merged into
    // the new record, and sandbox::wrap recreates the channel it binds.
    let _ = std::fs::remove_file(crate::registry::status_channel(root, name));
    let wrapped = crate::sandbox::wrap(root, cfg, &sandbox_name, &vars, socket_dir.as_deref())?;
    let command = match &wrapped {
        Some(profile) => {
            let binary = cfg
                .sandbox(&profile.name)
                .map(|s| s.command.clone())
                .unwrap_or_else(|| "bwrap".to_string());
            match profile.netns.as_deref() {
                Some(netns) => {
                    crate::sandbox::wrap_netns_command(netns, &binary, &profile.args, &command)
                }
                None => crate::sandbox::wrap_command(&binary, &profile.args, &command),
            }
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
        dir: dir.clone(),
        session: session.clone(),
        created: request.created.unwrap_or(now),
        updated: now,
        status: status.to_string(),
        orchestrator: orchestrator.clone(),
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
        objective: objective_slug.clone(),
    };
    // Write the record before creating the session: a crash between the two
    // leaves a restorable record instead of a tmux session mx cannot see.
    if let Err(e) = crate::registry::save(root, &agent) {
        if wrapped.as_ref().is_some_and(|p| p.netns.is_some()) {
            crate::sandbox::teardown_network(root, &session);
        }
        return Err(format!("cannot save agent state: {}", e));
    }
    if let Err(e) = tmux.new_session(&session, dir.to_str().unwrap_or(""), &command, &envs) {
        let _ = crate::registry::remove(root, &agent.name);
        if wrapped.as_ref().is_some_and(|p| p.netns.is_some()) {
            crate::sandbox::teardown_network(root, &session);
        }
        return Err(format!("cannot create tmux session: {}", e));
    }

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
    // Prime discovery polls the daemon for up to ten seconds. Do not hold the
    // registry flock while waiting for it.
    drop(lock);
    if is_prime && agent.prime_session_id.is_none() {
        let (identity, warning) = discover_prime_identity(root, cfg, harness, &agent);
        if let Some(warning) = warning {
            warnings.push(warning);
        }
        if let Some((session_file, session_id)) = identity {
            let mut updated = agent.clone();
            updated.prime_session_file = Some(session_file);
            updated.prime_session_id = Some(session_id);
            // The lock was released for discovery, so a concurrent kill may
            // have removed the record. Merge into the live record instead of
            // resurrecting it, and never assign this spawn's identity to a
            // different incarnation that reused the name.
            let _lock = crate::registry::lock(root)?;
            match crate::registry::find(root, &updated.name)? {
                Some(mut current)
                    if current.created == updated.created
                        && current.session == updated.session
                        && !is_terminal_status(&current.status) =>
                {
                    if current.prime_session_id.is_some() {
                        return Ok(Spawned {
                            agent: current,
                            warnings,
                        });
                    }
                    current.prime_session_file = updated.prime_session_file;
                    current.prime_session_id = updated.prime_session_id;
                    match crate::registry::save(root, &current) {
                        Ok(()) => {
                            return Ok(Spawned {
                                agent: current,
                                warnings,
                            })
                        }
                        Err(e) => warnings.push(format!(
                            "could not persist Prime session identity for `{}`: {}",
                            current.name, e
                        )),
                    }
                }
                Some(_) => warnings.push(format!(
                    "`{}` was replaced before its Prime identity could be recorded",
                    updated.name
                )),
                None => warnings.push(format!(
                    "`{}` was removed before its Prime identity could be recorded",
                    updated.name
                )),
            }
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
            // Read-modify-write under the registry lock. Saving the stale
            // slice entry could resurrect a record removed by kill --forget or
            // overwrite a concurrent status/task update.
            let _lock = match crate::registry::lock(root) {
                Ok(lock) => lock,
                Err(_) => continue,
            };
            let Ok(Some(mut current)) = crate::registry::find(root, &worker.name) else {
                continue;
            };
            // Another refresh may have adopted an identity while this one was
            // deciding; never overwrite a durable identity.
            if current.prime_session_id.is_some() {
                worker.prime_session_file = current.prime_session_file.clone();
                worker.prime_session_id = current.prime_session_id.clone();
                continue;
            }
            current.prime_session_file = Some(session_file.clone());
            current.prime_session_id = Some(session_id.clone());
            if crate::registry::save(root, &current).is_err() {
                continue;
            }
            worker.prime_session_file = Some(session_file.clone());
            worker.prime_session_id = Some(session_id.clone());
            claimed.insert(session_id);
            claimed.insert(session_file.to_string_lossy().to_string());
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
    _tmux: &Tmux,
    name: &str,
    fresh: bool,
    sandbox: Option<String>,
    mx_tools: Option<String>,
) -> Result<Worker, String> {
    let lock = crate::registry::lock(root)?;
    let original = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", name))?;
    let mut candidate = original.clone();
    if let Some(sandbox) = sandbox {
        candidate.sandbox = if sandbox.trim() == "none" {
            String::new()
        } else {
            sandbox
        };
    }
    if let Some(spec) = mx_tools {
        let policy = crate::policy::ToolPolicy::parse(&spec)?;
        candidate.mx_tools = if policy.is_unrestricted() {
            None
        } else {
            Some(policy.names().iter().map(|n| n.to_string()).collect())
        };
    }
    // Validate everything that can fail before stopping a live harness. A
    // failed restart must leave the worker running and its record untouched.
    if !candidate.dir.is_dir() {
        return Err(format!(
            "working directory no longer exists: {}",
            candidate.dir.display()
        ));
    }
    if cfg.harness(&candidate.harness).is_none() {
        return Err(format!(
            "harness `{}` is no longer configured; edit .multiplexeur/config.toml",
            candidate.harness
        ));
    }
    if !candidate.sandbox.trim().is_empty() && candidate.sandbox.trim() != "none" {
        if cfg.sandbox(candidate.sandbox.trim()).is_none() {
            return Err(format!(
                "unknown sandbox `{}` (available: {})",
                candidate.sandbox.trim(),
                if cfg.sandboxes.is_empty() {
                    "none configured; add [sandboxes.NAME] to .multiplexeur/config.toml".to_string()
                } else {
                    cfg.sandboxes
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ));
        }
    }
    let inherited = inherited_tools(root, &candidate.parent)?;
    let requested = policy_for_record(&candidate);
    if !requested.is_subset_of(&inherited) {
        return Err(format!(
            "tool policy `{}` widens what this worker's parent allows (allowed: {})",
            requested.spec(),
            inherited.describe()
        ));
    }
    let target = tmux_for(&candidate);
    match target.session_state(&candidate.session) {
        Ok(true) => target.kill_session(&candidate.session)?,
        Ok(false) => {}
        Err(e) => {
            return Err(format!(
                "cannot check tmux session `{}`: {}",
                candidate.session, e
            ))
        }
    }
    if !candidate.sandbox.trim().is_empty() {
        // The respawn creates a fresh namespace; the old one must go first or
        // `ip netns add` fails with EEXIST.
        crate::sandbox::teardown_network(root, &candidate.session);
    }
    // Do not hold the flock through respawn's Prime discovery. The expected
    // record comparison makes the gap safe against a concurrent spawn.
    drop(lock);
    let result = respawn_record(root, cfg, &target, &candidate, true, fresh, Some(&original));
    if result.is_err() {
        // Never persist a sandbox/policy change from a restart that failed,
        // and never overwrite a record another process created in the gap.
        let _lock = crate::registry::lock(root)?;
        if crate::registry::find(root, &original.name)?.is_none() {
            let _ = crate::registry::save(root, &original);
        }
    }
    result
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
    _tmux: &Tmux,
    workers: &mut [Worker],
) -> Option<String> {
    use std::collections::{HashMap, HashSet};
    // Sandboxed workers report through a writable channel because their
    // records are read-only. Merge those reports before computing anything.
    crate::registry::apply_status_channels(root);
    if let Ok(fresh) = crate::registry::list(root) {
        // The caller may hold a snapshot taken before the merge; use the
        // merged records so a self-reported `done` is visible immediately.
        for worker in workers.iter_mut() {
            if let Some(merged) = fresh.iter().find(|w| w.name == worker.name) {
                worker.status = merged.status.clone();
                worker.updated = merged.updated;
            }
        }
    }
    // Query each recorded server once. A record with an empty socket is the
    // pre-migration shared server, not whatever socket this process resolved.
    let mut sockets: Vec<String> = workers.iter().map(|w| tmux_for(w).socket).collect();
    sockets.sort();
    sockets.dedup();
    let mut panes_by_socket: HashMap<String, Vec<(String, crate::tmux::PaneInfo)>> = HashMap::new();
    let mut unavailable: HashSet<String> = HashSet::new();
    let mut tmux_warning = None;
    for socket in sockets {
        match Tmux::new(&socket).panes_state() {
            Ok(panes) => {
                panes_by_socket.insert(socket, panes);
            }
            Err(e) => {
                unavailable.insert(socket.clone());
                if tmux_warning.is_none() {
                    tmux_warning =
                        Some(format!("tmux sessions on `{}` unavailable: {}", socket, e));
                }
            }
        }
    }
    // (socket, session) -> present / live. A session is live when at least one
    // pane is alive; remain-on-exit keeps the session after the harness exits.
    let mut present: HashSet<(String, String)> = HashSet::new();
    let mut live: HashSet<(String, String)> = HashSet::new();
    for (socket, panes) in &panes_by_socket {
        for (session, pane) in panes {
            let key = (socket.clone(), session.clone());
            present.insert(key.clone());
            if !pane.dead {
                live.insert(key);
            }
        }
    }
    // One snapshot per harness: an alias may point at a different daemon
    // than the built-in Prime one, so a single roster reads the wrong one.
    let mut prime_snapshots: HashMap<String, crate::prime::Snapshot> = HashMap::new();
    let mut warning = tmux_warning;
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
        let socket = tmux_for(worker).socket;
        if unavailable.contains(&socket) {
            // An unreachable tmux server is unknown, not exited.
            continue;
        }
        let key = (socket, worker.session.clone());
        let pane_live = live.contains(&key);
        let session_present = present.contains(&key);
        if is_prime(&worker.harness) && !is_terminal_status(&worker.status) {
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
        if !session_present {
            if !is_terminal_status(&worker.status) {
                worker.status = "exited".to_string();
            }
            continue;
        }
        if !pane_live {
            if !is_terminal_status(&worker.status) {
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
    expected: Option<&Worker>,
) -> Result<Worker, String> {
    // Hold the lock for the expected-record check and the removal. `spawn`
    // re-checks duplicates itself, so the lock can be released before its
    // Prime discovery rather than blocking every writer for up to ten seconds.
    let lock = crate::registry::lock(root)?;
    // Restore passes the snapshot it listed. If another process changed or
    // forgot the record in the meantime, do not resurrect the stale copy.
    // Compare the full record: `updated` has one-second granularity, so a
    // concurrent forget+spawn in the same second could otherwise look equal.
    if let Some(expected) = expected {
        let unchanged = crate::registry::find(root, &old.name)?.is_some_and(|current| {
            crate::registry::to_json(&current) == crate::registry::to_json(expected)
        });
        if !unchanged {
            return Err(format!(
                "worker `{}` changed while restoring; left it alone",
                old.name
            ));
        }
    }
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
    drop(lock);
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
            mx_tools: Some(match old.mx_tools.as_ref() {
                Some(names) => crate::policy::ToolPolicy::from_names(names.iter().cloned()).spec(),
                // `None` means unrestricted. Passing `None` here would mean
                // "inherit from the parent" and silently narrow a worker.
                None => "all".to_string(),
            }),
            objective: old.objective.clone(),
        },
    );
    match result {
        Ok(mut spawned) => {
            // Resume deliberately sends no prompt, but the record must keep
            // the original task so the dashboard and `list --json` remain
            // useful after the restart. Re-read under the lock: a concurrent
            // kill --forget must not be undone by this metadata fixup.
            if spawned.agent.task != old.task {
                let _lock = crate::registry::lock(root)?;
                if let Some(mut current) = crate::registry::find(root, &spawned.agent.name)? {
                    if current.created == spawned.agent.created
                        && current.session == spawned.agent.session
                        && !is_terminal_status(&current.status)
                    {
                        current.task = old.task.clone();
                        crate::registry::save(root, &current)?;
                        spawned.agent.task = old.task.clone();
                    }
                }
            }
            Ok(spawned.agent)
        }
        Err(e) => {
            // Restore the old record only if the slot is still free. A
            // concurrent spawn in the gap owns the name now.
            if crate::registry::find(root, &old.name)?.is_none() {
                let _ = crate::registry::save(root, old);
            }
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
pub fn restore(root: &Path, cfg: &Config, _tmux: &Tmux) -> Result<Vec<Restored>, String> {
    // `list` is already in tree order, so parents still come before children.
    // Sorting by the stored depth broke that for legacy records (depth 0).
    let workers = crate::registry::list(root)?;
    let mut out = Vec::new();
    for worker in workers {
        if matches!(worker.status.as_str(), "killed" | "done" | "paused") {
            continue;
        }
        let handle = tmux_for(&worker);
        match handle.session_state(&worker.session) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => {
                out.push(Restored {
                    name: worker.name,
                    result: Err(format!(
                        "cannot check tmux session `{}`: {}",
                        worker.session, e
                    )),
                });
                continue;
            }
        }
        // Re-read under the lock: a record that changed or was forgotten
        // while this loop was running must not be respawned from a stale copy.
        let current = {
            let _lock = crate::registry::lock(root)?;
            match crate::registry::find(root, &worker.name)? {
                Some(current)
                    if crate::registry::to_json(&current) == crate::registry::to_json(&worker) =>
                {
                    current
                }
                _ => continue,
            }
        };
        if matches!(current.status.as_str(), "killed" | "done" | "paused") {
            continue;
        }
        let result = respawn_record(root, cfg, &handle, &current, true, false, Some(&current))
            .map(|w| format!("{} ({})", w.name, w.session));
        out.push(Restored {
            name: current.name,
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
            // A crash can leave a tmux session without a record. Close the
            // session name spawn would have derived on this server.
            if let Ok(cfg) = Config::load(root) {
                let session = session_name(&cfg, &session_slug(name.trim(), 36));
                if let Ok(true) = tmux.session_state(&session) {
                    let _ = tmux.kill_session(&session);
                }
            }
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
    // Resolve the Prime roster once for the whole subtree. A shared daemon is
    // queried freshly: kill must not act on an active id cached two seconds
    // ago, especially after a resume changed that id.
    let needs_prime = subtree
        .iter()
        .any(|w| is_prime(&w.harness) && crate::prime::has_identity(w));
    // One fresh snapshot per distinct harness: alias `prime-fast` may point
    // at a different daemon than the built-in `prime`, so selecting the
    // first Prime-like record stopped the wrong installation.
    let mut prime: std::collections::HashMap<
        String,
        (crate::config::Harness, crate::prime::Snapshot),
    > = std::collections::HashMap::new();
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
                format!("Prime harness `{}` is no longer configured", worker.harness)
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
        let handle = tmux_for(&worker);
        match handle.session_state(&worker.session) {
            Ok(true) => handle.kill_session(&worker.session)?,
            Ok(false) => {}
            Err(e) => {
                return Err(format!(
                    "cannot check tmux session `{}`: {}",
                    worker.session, e
                ))
            }
        }
        if !worker.sandbox.trim().is_empty() {
            // A filtered sandbox owns a namespace, a veth pair and a host
            // table. Removing the session is the moment they stop earning
            // their keep; teardown is a no-op for an isolated/shared profile.
            crate::sandbox::teardown_network(root, &worker.session);
        }
        // A status report that raced the kill must not resurrect a live
        // status on the next refresh.
        let _ = std::fs::remove_file(crate::registry::status_channel(root, &worker.name));
        if forget {
            crate::registry::remove(root, &worker.name)?;
            // The record is gone, so its inbox cursor would be an orphan:
            // a later worker reusing the name must start from a clean slate.
            crate::inbox::remove_cursor(root, &worker.name)?;
            if is_omp(&worker.harness) {
                // Keep the transcript on plain kill so restart can resume it,
                // but a forgotten worker must not leak a conversation into a
                // future worker that reuses the session name.
                let _ = std::fs::remove_dir_all(omp_session_dir(root, &worker.session));
            }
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
    fn walk(
        all: &[Worker],
        parent: &str,
        seen: &mut std::collections::HashSet<String>,
        out: &mut Vec<Worker>,
    ) {
        for worker in all.iter().filter(|w| w.parent == parent) {
            if !seen.insert(worker.name.clone()) {
                continue;
            }
            walk(all, &worker.name, seen, out);
            out.push(worker.clone());
        }
    }
    let all = crate::registry::list(root)?;
    let mut seen = std::collections::HashSet::new();
    // Seed the target so a hand-edited parent cycle cannot add it twice.
    seen.insert(name.to_string());
    let mut found = Vec::new();
    walk(&all, name, &mut seen, &mut found);
    Ok(found)
}

/// Wait for workers to finish. Shared by the MCP tool and `mx worker wait`,
/// so both surfaces behave identically.
///
/// A harness that answered keeps its pane alive, so its status never clears on
/// its own; stable terminal output is treated as finished after a short delay.
pub fn wait(
    root: &Path,
    _tmux: &Tmux,
    names: Option<Vec<String>>,
    timeout_secs: u64,
) -> Result<String, String> {
    use std::collections::{HashMap, HashSet};
    let timeout = timeout_secs.clamp(1, 120);
    // An empty list means "all workers", matching the CLI and the tool schema.
    let names = names.filter(|n| !n.is_empty());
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
        let mut workers = crate::registry::list(root)?;
        // Keep the final summary and the pending set on the same statuses the
        // dashboard and `list` show; a dead pane must not read "running".
        let _ = refresh_statuses(root, prime_cfg.as_ref(), _tmux, &mut workers);
        if !unknown.is_empty() {
            unknown.retain(|name| !workers.iter().any(|w| &w.name == name));
            if !unknown.is_empty() && started.elapsed() >= std::time::Duration::from_secs(2) {
                return Err(format!("unknown worker `{}`", unknown.join(", ")));
            }
        }
        let has_prime = workers
            .iter()
            .any(|w| is_prime(&w.harness) && selected(w) && crate::prime::has_identity(w));
        if has_prime {
            if let Some(cfg) = prime_cfg.as_ref() {
                for w in workers.iter().filter(|w| {
                    is_prime(&w.harness) && selected(w) && crate::prime::has_identity(w)
                }) {
                    prime_snapshots
                        .insert(w.harness.clone(), prime_snapshot(cfg, &w.harness, false));
                }
            }
        }
        // One pane snapshot per recorded socket. A transport failure is an
        // error, not an empty world that finishes every worker.
        let mut handles: HashMap<String, Tmux> = HashMap::new();
        for w in workers.iter().filter(|w| selected(w)) {
            let socket = tmux_for(w).socket;
            handles
                .entry(socket.clone())
                .or_insert_with(|| Tmux::new(&socket));
        }
        let mut alive: HashSet<(String, String)> = HashSet::new();
        for (socket, handle) in &handles {
            let panes = handle
                .panes_state()
                .map_err(|e| format!("cannot list tmux panes on socket `{}`: {}", socket, e))?;
            for (session, pane) in panes {
                if !pane.dead {
                    alive.insert((socket.clone(), session));
                }
            }
        }
        let pending: Vec<String> = workers
            .iter()
            .filter(|w| selected(w))
            .filter(|w| {
                if is_finished_status(&w.status) {
                    return false;
                }
                let key = (tmux_for(w).socket, w.session.clone());
                if is_prime(&w.harness) && crate::prime::has_identity(w) {
                    // A Prime session outlives its client pane. Follow the
                    // daemon row; a saved/archived session is not pending. If
                    // the roster failed, fall back to the pane instead of
                    // declaring the worker finished.
                    return match prime_snapshots.get(&w.harness).and_then(|s| s.as_ref()) {
                        Some(snapshot) if snapshot.error.is_none() => snapshot.row_for(w).is_some(),
                        _ => alive.contains(&key),
                    };
                }
                alive.contains(&key)
            })
            .map(|w| w.name.clone())
            .collect();
        let mut settled = Vec::new();
        let now = std::time::Instant::now();
        for w in workers.iter().filter(|w| pending.contains(&w.name)) {
            let key = (tmux_for(w).socket, w.session.clone());
            let handle = handles.get(&key.0).cloned().unwrap_or_else(|| tmux_for(w));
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
                    crate::prime::status_for_row(row, alive.contains(&key)),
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
            // A failed capture is unknown output, not a stable empty pane.
            let Some(hash) = handle
                .capture(&w.session, 40)
                .ok()
                .map(|t| crate::util::fnv1a(&crate::util::sanitize_terminal_text(&t)))
            else {
                continue;
            };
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
            let finished: Vec<String> = workers
                .iter()
                .filter(|w| selected(w))
                .filter(|w| is_finished_status(&w.status) || settled.contains(&w.name))
                .map(|w| w.name.clone())
                .collect();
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
                if finished.is_empty() {
                    "none".to_string()
                } else {
                    finished.join(", ")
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
    let outcome = (|| -> Result<Worker, String> {
        let _lock = crate::registry::lock(root)?;
        let mut agent = crate::registry::find(root, name)?
            .ok_or_else(|| format!("agent `{}` does not exist", name))?;
        agent.status = status.to_string();
        agent.updated = crate::util::now_secs();
        crate::registry::save(root, &agent)?;
        Ok(agent)
    })();
    match outcome {
        Ok(agent) => {
            // A channel left over from an earlier sandboxed self-report would
            // otherwise be merged back on the next refresh: apply_status_channels
            // rewrites the record whenever the channel's status differs, and it
            // carries the old timestamp. The record just written wins.
            let _ = std::fs::remove_file(crate::registry::status_channel(root, name));
            Ok(agent)
        }
        Err(first) => {
            // Inside a sandbox `.multiplexeur` is read-only, so even the
            // registry lock cannot be taken. Leave the self-report in this
            // worker's channel; the host merges it on the next refresh. Only
            // the caller's own status can be reported this way: no other
            // channel file is writable in the sandbox.
            crate::registry::write_status_channel(root, name, status).map_err(|_| first.clone())?;
            let mut agent = crate::registry::find(root, name)?.ok_or(first)?;
            agent.status = status.to_string();
            agent.updated = crate::util::now_secs();
            Ok(agent)
        }
    }
}

/// Send a prompt to a worker and mark it running as one locked sequence.
///
/// Both the CLI `send` and the MCP `message_worker` tool call this: doing
/// `find` + `send_text` + `save` by hand could resurrect a record that a
/// concurrent kill removed in between.
pub fn send(root: &Path, _tmux: &Tmux, name: &str, text: &str) -> Result<Worker, String> {
    if text.trim().is_empty() {
        return Err("message cannot be empty".to_string());
    }
    let _lock = crate::registry::lock(root)?;
    let mut agent = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", name))?;
    let target = tmux_for(&agent);
    if !target.session_live(&agent.session) {
        return Err(format!("worker `{}` is not running", agent.name));
    }
    target.send_text(&agent.session, text)?;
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
