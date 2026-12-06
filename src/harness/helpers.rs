//! Per-worker filesystem helpers a driver's spawn plan relies on.

use std::path::{Path, PathBuf};

/// Directory holding one worker's OMP conversations, keyed by its tmux session
/// name. The prefix and slug are already validated, so the path stays simple.
pub fn omp_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("omp")
        .join("sessions")
        .join(session)
}

/// Directory holding one worker's Unharnessed conversations, keyed by its
/// tmux session name. Unharnessed otherwise stores every conversation of a
/// project in one place, so `--continue` would resume whichever worker last
/// wrote there; a dedicated directory isolates this worker from its siblings.
pub(super) fn unharnessed_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("unharnessed")
        .join("sessions")
        .join(session)
}

/// The daemon socket jcode binds for one worker.
///
/// jcode dials a shared daemon socket by default, and that daemon owns MCP
/// servers: the first client's environment (its MX_AGENT) would become every
/// later worker's identity. A socket of its own gives each worker a daemon
/// that inherited that worker's environment, and the daemon survives a client
/// restart on the same path.
pub(super) fn jcode_socket(root: &Path, session: &str) -> PathBuf {
    let slug = crate::util::slugify(&crate::mcpconfig::session_key(session, root));
    let name = format!("{slug}.sock");
    let in_state = crate::util::project_state_dir(root)
        .join("jcode")
        .join(&name);
    // A Unix socket path is capped at 108 bytes (sun_path). A deep project
    // root plus a long worker name overflows it, so fall back to a short
    // per-worker directory outside the project: `<runtime or tmp>` plus
    // `mx-jcode-<uid>-<hash>` names the worker, so two jcode
    // workers never share one daemon (and one identity).
    if in_state.as_os_str().len() > 96 {
        let key = crate::util::fnv1a(&format!("{}:{}", root.display(), session));
        let runtime = crate::util::runtime_dir();
        let base = if runtime.is_empty() {
            std::env::temp_dir()
        } else {
            PathBuf::from(runtime)
        };
        let dir = base.join(format!("mx-jcode-{}-{:x}", crate::util::uid(), key));
        // The worker slug in `name` can be long enough to push the socket past
        // the same sun_path cap this fallback exists for. Hash it down rather
        // than truncate the path: a cut path could collide or lose the `.sock`
        // suffix jcode needs.
        let file = if dir.join(&name).as_os_str().len() > 96 {
            format!("{:x}.sock", crate::util::fnv1a(&name))
        } else {
            name
        };
        return dir.join(file);
    }
    in_state
}
