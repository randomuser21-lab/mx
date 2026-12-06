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
