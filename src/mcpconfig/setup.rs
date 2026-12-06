//! The single dispatch point that turns a harness name into an [`McpSetup`].
use std::path::{Path, PathBuf};

pub struct McpSetup {
    pub args: Vec<String>,
    pub files: Vec<PathBuf>,
}

/// Prepare the MCP wiring for one worker session of `harness`.
///
/// `worker` is the session's own name; `parent` is the worker that spawned it.
/// They must stay distinct: `message_parent` targets the parent, `spawn_worker`
/// records this worker as the parent of its children.
///
/// `dir` is the worker's working directory. It is kept for harnesses that
/// resolve configuration relative to where they start. `socket` is the tmux
/// socket the worker lives on; harnesses that do not document environment
/// inheritance get it in argv so nested calls cannot drift to another server.
pub fn setup_in(
    root: &Path,
    harness: &str,
    worker: &str,
    parent: &str,
    dir: &Path,
    socket: &str,
    policy: &crate::policy::ToolPolicy,
) -> Result<McpSetup, String> {
    // One dispatch point. A harness mx does not know gets the empty default
    // rather than a guessed integration.
    crate::harness::HarnessKind::from_name(harness)
        .driver()
        .setup_mcp(&crate::harness::HarnessCtx::new(
            root, worker, parent, dir, socket, policy,
        ))
}
