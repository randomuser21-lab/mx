//! Resolve this server's tool policy from the worker record on the host.
use crate::policy::ToolPolicy;
use crate::registry;
use std::path::Path;

/// Resolve this server's policy from the worker record on the host.
///
/// `MX_TOOLS` in the worker's environment is deliberately not consulted for
/// a named worker: a worker can unset it, so trusting it would make
/// the policy a suggestion. The record is the host-side authority. An
/// unnamed server is the orchestrator's own `mx mcp` and is unrestricted.
pub(super) fn policy_for(root: &Path, agent: &str) -> ToolPolicy {
    if agent.trim().is_empty() {
        return ToolPolicy::all();
    }
    match registry::find(root, agent) {
        Ok(Some(worker)) => match worker.mx_tools {
            Some(names) => ToolPolicy::from_names(names),
            None => ToolPolicy::all(),
        },
        // A record that exists but cannot be read must not widen the policy,
        // and a record deleted while the worker still runs denies everything.
        Err(_) | Ok(None) => ToolPolicy::from_names(Vec::<String>::new()),
    }
}
