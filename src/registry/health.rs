//! `Health`: what the pane says about one worker's harness.
//!
//! It lives beside the record because it is a field of it, and a data module
//! that has to name the lifecycle layer to describe its own field is a
//! back-edge (`registry -> worker`). `worker` re-exports it, so the call sites
//! and their spelling (`worker::Health`) are unchanged.

/// Liveness of one worker's harness, derived from its pane.
///
/// Presentation only: it never writes back into `status`. A harness whose
/// provider answers 404 on every request keeps `status: "running"`, and a
/// transient 404 while a model list loads must not relabel a live worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Health {
    /// Nothing wrong mx can see: the pane is quiet, dead, or too young to
    /// judge.
    Ok,
    /// The pane is alive and its harness has not written for
    /// `worker::health::STALL_AFTER_SECS`.
    Stalled,
    /// The pane's tail names a cause the harness will not recover from.
    Error(String),
    /// mx could not look at the pane at all: tmux is unreachable.
    Unknown,
}

impl Health {
    /// The word `mx worker list --json` reports.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Stalled => "stalled",
            Health::Error(_) => "error",
            Health::Unknown => "unknown",
        }
    }
}
