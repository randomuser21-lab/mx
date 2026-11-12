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
    for _ in 0..64 {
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
    if slug.chars().count() < crate::util::slugify(name).chars().count() {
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
    let orchestrator = request
        .orchestrator
        .filter(|o| !o.trim().is_empty())
        .unwrap_or_else(|| orchestrator_session(cfg, tmux));
    let parent = request
        .parent
        .filter(|p| !p.trim().is_empty())
        .or_else(|| env::var("MX_AGENT").ok().filter(|p| !p.trim().is_empty()))
        .unwrap_or_default();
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
    let mcp = crate::mcpconfig::setup_in(root, &harness.name, name, &parent, &dir)?;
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
    };
    let command = harness.build_command(&vars);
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
    };
    if let Err(e) = crate::registry::save(root, &agent) {
        let _ = tmux.kill_session(&agent.session);
        return Err(format!("cannot save agent state: {}", e));
    }
    Ok(Spawned { agent, warnings })
}

pub fn restart(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    name: &str,
    fresh: bool,
) -> Result<Worker, String> {
    let _lock = crate::registry::lock(root)?;
    let old = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", name))?;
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
    harness == "omp"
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
            task: if resume && is_omp(&harness.name) && !fresh {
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
    for worker in subtree {
        if tmux.has_session(&worker.session) {
            tmux.kill_session(&worker.session)?;
        }
        if forget {
            crate::registry::remove(root, &worker.name)?;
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
    loop {
        let workers = crate::registry::list(root)?;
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
                !matches!(w.status.as_str(), "done" | "killed" | "error")
                    && alive.contains(&w.session)
            })
            .map(|w| w.name.clone())
            .collect();
        let mut settled = Vec::new();
        let now = std::time::Instant::now();
        for w in workers.iter().filter(|w| pending.contains(&w.name)) {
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
        if still_working.is_empty() || now >= deadline {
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
/// The CLI and MCP call sites live in files owned by another change; this
/// helper is the locked form they should use instead of `find` + `send_text`
/// + `save`, which could otherwise resurrect a record killed in between.
#[allow(dead_code)]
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

pub fn orchestrator_session(cfg: &Config, tmux: &Tmux) -> String {
    if !cfg.general.orchestrator_session.trim().is_empty() {
        return cfg.general.orchestrator_session.trim().to_string();
    }
    // An agent's env carries the orchestrator it was started from. It is more
    // reliable than the current tmux client session, which is whatever the
    // user happens to be looking at (often the dashboard).
    if let Ok(v) = env::var("MX_ORCHESTRATOR") {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    if let Some(current) = tmux.current_session() {
        if !current.trim().is_empty() {
            return current;
        }
    }
    String::new()
}

pub fn orchestrator_session_for_tui(tmux: &Tmux, root: &Path) -> String {
    if let Ok(cfg) = Config::load(root) {
        if !cfg.general.orchestrator_session.trim().is_empty() {
            return cfg.general.orchestrator_session.trim().to_string();
        }
    }
    if let Ok(v) = env::var("MX_ORCHESTRATOR") {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    if crate::tmux::inside_tmux() {
        let current = tmux.current_session().unwrap_or_default();
        if !current.is_empty() && !is_agent_session(root, &current) {
            return current;
        }
        return unmanaged_session(tmux, root);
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
