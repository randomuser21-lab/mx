use super::*;
use crate::config::{Config, Vars};
use crate::registry::Worker;
use crate::util::display_safe;
use std::path::{Path, PathBuf};

/// Turn a pane shell's "command not found" into the mx-level error a user can
/// act on. The raw text names a shell and a line number; it does not name the
/// harness that was resolved or the harnesses that are installed.
pub(crate) fn missing_harness_hint(
    error: &str,
    harness: &crate::config::Harness,
    available: &[String],
) -> Option<String> {
    if !error.contains("command not found") {
        return None;
    }
    let binary = harness.command.split_whitespace().next()?;
    let binary = binary.trim_matches('"').trim_matches('\'');
    if binary.is_empty() || !error.contains(binary) {
        return None;
    }
    let available = if available.is_empty() {
        "none configured".to_string()
    } else {
        available.join(", ")
    };
    Some(format!(
        "harness `{}` is not installed: `{}` was not found on PATH (available: {}); install it or pass --harness",
        display_safe(&harness.name, false),
        display_safe(binary, false),
        display_safe(&available, false)
    ))
}

/// Resolve and canonicalise a working directory a worker will run in.
///
/// Shared by `spawn` and `spawn_team` so a missing or unresolvable directory
/// is reported the same way whether one worker or a whole team asked for it.
pub(crate) fn resolve_working_dir(dir: PathBuf) -> Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err(format!(
            "working directory does not exist: {}",
            display_safe(&dir.display().to_string(), false)
        ));
    }
    dir.canonicalize().map_err(|e| {
        format!(
            "cannot resolve working directory: {}",
            display_safe(&e.to_string(), false)
        )
    })
}

/// Resolve the harness and reject a model request it cannot carry on its
/// command line.
pub(crate) fn resolve_harness<'a>(
    cfg: &'a Config,
    name: &str,
    model: &str,
) -> Result<&'a crate::config::Harness, String> {
    let harness = cfg.harness(name).ok_or_else(|| {
        format!(
            "unknown harness `{}` (available: {})",
            display_safe(name, false),
            cfg.harnesses
                .iter()
                .map(|h| display_safe(&h.name, false))
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    if !model.trim().is_empty() && harness.model_args.is_empty() {
        return Err(format!(
            "harness `{}` takes no model on its command line; add model_args = [\"--model\", \"{{model}}\"] to its [harnesses.{}] table, or drop --model",
            display_safe(&harness.name, false),
            display_safe(&harness.name, false)
        ));
    }
    Ok(harness)
}

/// Resolve the durable Prime identity carried by the request.
///
/// A record can outlive its transcript (user cleanup, a different agent dir,
/// or a daemon-only fixture). Probe the path, but keep the identity: the file
/// may be materialized between this check and the daemon open. `restore` is
/// the one path that erases identity after a reboot.
pub(crate) fn prime_state(
    request: &SpawnRequest,
    is_prime: bool,
) -> (Option<PathBuf>, Option<String>, bool) {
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
    (prime_session_file, prime_session_id, prime_resume)
}

/// Resolve the orchestrator, parent and depth for this spawn, enforcing the
/// nesting limit. Returns `(orchestrator, parent, depth)`.
pub(crate) fn resolve_lineage(
    cfg: &Config,
    tmux: &dyn crate::backend::Backend,
    request: &SpawnRequest,
    name: &str,
    existing: &[Worker],
) -> Result<(String, String, usize), String> {
    let orchestrator = request
        .orchestrator
        .clone()
        .filter(|o| !o.trim().is_empty())
        .unwrap_or_else(|| orchestrator_session_among(cfg, tmux, existing));
    let parent = request_parent(request, name);
    // Depth is only meaningful for agents spawned by another agent; a direct
    // spawn from the orchestrator is depth 0.
    let depth = if parent.is_empty() {
        0
    } else {
        depth_in(existing, &parent) + 1
    };
    if depth > cfg.general.max_depth {
        return Err(format!(
            "worker nesting limit reached (max_depth = {}); ask the orchestrator to spawn this task",
            cfg.general.max_depth
        ));
    }
    Ok((orchestrator, parent, depth))
}

/// Resolve the tool policy for this worker.
///
/// A worker may only narrow the tool policy it inherits. An orchestrator has
/// no parent record, so it starts unrestricted.
pub(crate) fn resolve_tools(
    root: &Path,
    requested: Option<&str>,
    parent: &str,
) -> Result<crate::policy::ToolPolicy, String> {
    let inherited_tools = inherited_tools(root, parent)?;
    Ok(match requested {
        Some(spec) => {
            let requested = crate::policy::ToolPolicy::parse(spec)?;
            if !requested.is_subset_of(&inherited_tools) {
                return Err(format!(
                    "tool policy `{}` widens what this worker's parent allows (allowed: {})",
                    display_safe(spec.trim(), false),
                    display_safe(&inherited_tools.describe(), false)
                ));
            }
            requested
        }
        None => inherited_tools,
    })
}

/// Resolve the objective slug and its document.
///
/// The objective is a slug in the record and a document in the brief. Read it
/// once here: `config::brief` is a pure function, and the file may not exist
/// yet when a parent names an objective it has not written down.
pub(crate) fn resolve_objective(root: &Path, objective: &str) -> (String, String) {
    let objective_slug = crate::objective::slug(objective);
    let objective_slug = if objective.trim().is_empty() {
        String::new()
    } else {
        objective_slug
    };
    let objective_doc = if objective_slug.is_empty() {
        String::new()
    } else {
        crate::objective::read(root, &objective_slug).unwrap_or_default()
    };
    (objective_slug, objective_doc)
}

/// Build the brief text injected into the worker's environment and prompt.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_brief(
    cfg: &Config,
    name: &str,
    task: &str,
    dir: &Path,
    session: &str,
    orchestrator: &str,
    parent: &str,
    root: &Path,
    objective_slug: &str,
    objective_doc: &str,
    mx_tools: &crate::policy::ToolPolicy,
) -> String {
    if !cfg.general.brief {
        return String::new();
    }
    let base = crate::config::brief(
        &Vars {
            name,
            task,
            dir: dir.to_str().unwrap_or(""),
            session,
            orchestrator,
            parent,
            root: root.to_str().unwrap_or(""),
            brief: "",
            model: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: objective_slug,
            objective_text: objective_doc,
        },
        // The worker's own policy: a restricted worker must not read an
        // inventory of tools its next call is refused.
        mx_tools,
    );
    if cfg.general.brief_extra.trim().is_empty() {
        base
    } else {
        format!(
            "{}\nAdditional project instructions:\n{}\n",
            base,
            cfg.general.brief_extra.trim()
        )
    }
}

/// Build the environment list handed to `tmux new-session`. The order is the
/// contract the fake-tmux tests pin.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_envs(
    name: &str,
    session: &str,
    orchestrator: &str,
    root: &Path,
    parent: &str,
    depth: usize,
    brief_text: &str,
    socket: &str,
    mx_tools: &crate::policy::ToolPolicy,
) -> Vec<(String, String)> {
    vec![
        ("MX_AGENT".to_string(), name.to_string()),
        // The OMP extension runs in-process and can lose MX_AGENT when the
        // harness starts a child session; MX_WORKER gives it a stable name.
        ("MX_WORKER".to_string(), name.to_string()),
        ("MX_AGENT_SESSION".to_string(), session.to_string()),
        ("MX_ORCHESTRATOR".to_string(), orchestrator.to_string()),
        ("MX_PROJECT".to_string(), root.display().to_string()),
        ("MX_PARENT".to_string(), parent.to_string()),
        ("MX_DEPTH".to_string(), depth.to_string()),
        // Only the OMP extension consumes this: it appends the brief through
        // before_agent_start, which keeps .omp/APPEND_SYSTEM.md visible.
        ("MX_BRIEF".to_string(), brief_text.to_string()),
        (
            "MX_BIN".to_string(),
            crate::mcpconfig::mx_binary().display().to_string(),
        ),
        // Keep nested mx calls on the same tmux server as their parent.
        ("MX_TMUX_SOCKET".to_string(), socket.to_string()),
        // The MCP server and the native extensions refuse tools outside this
        // policy, even when a harness passes its own environment through.
        ("MX_TOOLS".to_string(), mx_tools.spec()),
    ]
}

/// Build the worker record written to the registry before the session exists.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_record(
    request: &SpawnRequest,
    name: &str,
    harness_name: &str,
    task: &str,
    dir: &Path,
    session: &str,
    orchestrator: &str,
    parent: &str,
    depth: usize,
    socket: &str,
    prime_session_file: Option<PathBuf>,
    prime_session_id: Option<String>,
    mx_tools: &crate::policy::ToolPolicy,
    objective_slug: &str,
    now: u64,
) -> Worker {
    // A freshly restarted harness needs the user (or a new prompt); the old
    // `done` status must not survive the restart.
    let status = if task.is_empty() {
        "waiting"
    } else {
        "running"
    };
    Worker {
        name: name.into(),
        harness: harness_name.into(),
        task: task.into(),
        dir: dir.into(),
        session: session.into(),
        created: request.created.unwrap_or(now),
        updated: now,
        status: status.into(),
        orchestrator: orchestrator.into(),
        parent: parent.into(),
        depth,
        socket: socket.into(),
        prime_session_file: prime_session_file.map(Box::from),
        prime_session_id: prime_session_id.map(Box::from),
        mx_tools: if mx_tools.is_unrestricted() {
            None
        } else {
            Some(mx_tools.names().iter().map(|n| n.to_string()).collect())
        },
        objective: objective_slug.into(),
        model: request.model.trim().into(),
        // Not in the record: a freshly spawned worker has not been judged yet.
        health: Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    }
}
/// The parent a request records, with a self-reference normalized to none.
///
/// Both the spawn body and the spawn hook need it, and the hook runs before
/// the registry lock, so the rule lives here instead of twice.
pub(crate) fn request_parent(request: &SpawnRequest, name: &str) -> String {
    let parent = infer_parent(request.parent.as_deref());
    if parent == name {
        String::new()
    } else {
        parent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_harness_binary_names_the_harness_and_alternatives() {
        let cfg = Config::default();
        let harness = cfg.harness("claude").expect("claude is built in");
        let available: Vec<String> = cfg.harnesses.iter().map(|h| h.name.clone()).collect();
        let shell = "harness exited immediately in `mx-agent-1`: zsh:1: command not found: claude";
        let hint = missing_harness_hint(shell, harness, &available).expect("a hint");
        assert!(hint.contains("harness `claude` is not installed"), "{hint}");
        assert!(hint.contains("available:"), "{hint}");
        assert!(hint.contains("omp"), "{hint}");
        // A different failure keeps its raw text: only the missing-binary case
        // is rewritten.
        assert!(missing_harness_hint("pane died", harness, &available).is_none());
        // A shell that names another command is not this harness.
        let other = "zsh:1: command not found: codex";
        assert!(missing_harness_hint(other, harness, &available).is_none());
    }
}
