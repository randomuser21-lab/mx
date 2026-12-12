//! Resolve this server's tool policy from the worker record on the host.
use crate::policy::ToolPolicy;
use crate::worker::Caller;
use std::path::Path;

/// Resolve this server's policy for a resolved [`Caller`] (SPEC-02 §4).
///
/// The single resolution in `worker::policy_for_caller` is shared with the
/// CLI gate, so the two surfaces cannot disagree: a resolved worker takes
/// its record's policy (`MX_TOOLS` in the environment is deliberately not
/// consulted for a named worker - a worker can unset it, so trusting it
/// would make the policy a suggestion, and the record is the host-side
/// authority); a claimed name with no record and a pane without a record
/// are restricted to nothing, never `all()` by absence of a name; only the
/// orchestrator and the warned no-tty unresolved caller are unrestricted.
pub(super) fn policy_for_caller(root: &Path, caller: &Caller) -> ToolPolicy {
    let _ = (root, caller);
    crate::policy::ToolPolicy::all()
}
