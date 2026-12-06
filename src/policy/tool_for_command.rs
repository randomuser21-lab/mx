//! Map an `mx worker` invocation to the mx tool it performs.
use super::NAVIGATE;

/// Map an `mx worker` invocation (or a top-level navigation verb) to the mx
/// tool it performs. `None` means the command is not part of the gated tool
/// surface and a restricted worker may not run it.
pub fn tool_for_command<'a>(
    subcommand: &str,
    target: Option<&'a str>,
    parent: Option<&'a str>,
) -> Option<&'static str> {
    match subcommand {
        "list" | "ls" => Some("list_workers"),
        // The native extensions read only their own children; this verb is
        // gated as the tool it serves, not as list_workers.
        "children" => Some("message_children"),
        "capture" | "tail" | "read" => Some("read_worker"),
        // The inbox is a second way to read a worker's report, so it needs
        // the same capability as `capture`; the outbound message log is a
        // third way to read one.
        "inbox" | "messages" => Some("read_worker"),
        "status" => Some("set_worker_status"),
        // A worker's own result report is a message to its parent, and the
        // parent reads it back with `read_worker`. Mapping it to
        // message_parent is what lets a `parent-only` worker finish: it holds
        // exactly message_parent, and without this arm it could only ever
        // settle on the idle timeout.
        "submit-result" | "submit_result" | "submit" => Some("message_parent"),
        "wait" => Some("wait_workers"),
        "spawn" | "new" | "start" => Some("spawn_worker"),
        "spawn-team" | "spawn_team" | "team" => Some("spawn_team"),
        // `mx back` and `mx worker open` move the attached tmux client. A
        // worker allowed to run them can take over the orchestrator's
        // terminal, so they are one navigation capability.
        "back" | "home" | "open" | "attach" | "go" => Some(NAVIGATE),
        // One message to every live worker of a scope, so it is gated as
        // the tool it serves.
        "broadcast" => Some("message_objective"),
        "send" | "message" => match (target, parent) {
            (Some(target), Some(parent)) if target == parent => Some("message_parent"),
            _ => Some("message_worker"),
        },
        // `restore` recreates dead harnesses: it is a spawn under another name.
        "restore" => Some("spawn_worker"),
        // restart and kill have no MCP tool (the MCP surface deliberately has
        // neither a restart nor a fresh flag), so there is nothing to gate
        // them as: a restricted worker must not stop or relaunch its parent's
        // sessions. They fall through to `None` like the unmapped verbs.
        _ => None,
    }
}
