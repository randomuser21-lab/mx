//! The caller-identity helpers the CLI surfaces share. Identity is the
//! resolved [`Caller`](crate::worker::Caller) (SPEC-02): a pane worker by its
//! record, a no-tty claimed name only when a record backs it, a pane without
//! a record with no claim, and only then the orchestrator.

use crate::worker::Caller;
use std::env;
use std::path::Path;

/// The claimed caller name for legacy consumers that have not migrated to
/// [`Caller`] yet (feedback prune, channel scoping, the send log). A pane
/// without a record returns `Some("")`: present enough that `is_some()`
/// consumers treat it as a worker (feedback prune refuses it), while
/// `unwrap_or_default()` consumers see the same empty sender as before.
pub(crate) fn caller_name(root: &Path) -> Option<String> {
    match crate::worker::resolve_caller(root) {
        Caller::Worker { name, .. } => Some(name),
        Caller::NoTty { env_name } => env_name,
        Caller::PaneWithoutRecord { .. } => Some(String::new()),
        Caller::Orchestrator => None,
    }
}

/// The worker identity from the environment alone. Retained for the
/// channel surfaces (`inbox_caller`): the status shorthand no longer reads
/// it.
pub(crate) fn env_agent() -> Option<String> {
    env::var("MX_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("MX_WORKER").ok().filter(|v| !v.trim().is_empty()))
}
