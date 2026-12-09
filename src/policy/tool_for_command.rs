//! Map an `mx worker` invocation to the mx tool it performs.
//!
//! The `parent` argument is the resolved caller's *record* parent (see
//! `commands::policy::caller_parent`), never the exported `MX_PARENT`
//! environment (ID-06): classifying a `send` from the environment let a
//! restricted worker forge the `message_parent` class for any target it
//! named as its parent.
use super::NAVIGATE;

/// Map an `mx worker` invocation (or a top-level navigation verb) to the mx
/// tool it performs. `None` means the command is not part of the gated tool
/// surface and a restricted worker may not run it.
pub(crate) fn tool_for_command<'a>(
    subcommand: &str,
    target: Option<&'a str>,
    parent: Option<&'a str>,
) -> Option<&'static str> {
    match subcommand {
        "list" | "ls" => Some("list_workers"),
        // The native extensions read only their own children; this verb is
        // gated as the tool it serves, not as list_workers.
        "children" => Some("message_children"),
        // Reading a worker's terminal, its inbox and the outbound message
        // log are three surfaces on the same capability.
        "capture" | "tail" | "read" | "inbox" | "messages" => Some("read_worker"),
        "status" => Some("set_worker_status"),
        // A worker's own result report is a message to its parent, and the
        // parent reads it back with `read_worker`. Mapping it to
        // message_parent is what lets a `parent-only` worker finish: it holds
        // exactly message_parent, and without this arm it could only ever
        // settle on the idle timeout.
        "submit-result" | "submit_result" | "submit" => Some("message_parent"),
        "wait" => Some("wait_workers"),
        // Spawning children and restoring lost sessions are one capability:
        // a restore is a spawn under another name.
        "spawn" | "new" | "start" | "restore" => Some("spawn_worker"),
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
        // restart and kill have no MCP tool (the MCP surface deliberately has
        // neither a restart nor a fresh flag), so there is nothing to gate
        // them as: a restricted worker must not stop or relaunch its parent's
        // sessions. They fall through to `None` like the unmapped verbs.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::tool_for_command;

    #[test]
    fn send_classifies_by_the_record_parent_it_is_given() {
        // The parent direction, when the argument is the record parent.
        assert_eq!(
            tool_for_command("send", Some("lead"), Some("lead")),
            Some("message_parent")
        );
        assert_eq!(
            tool_for_command("send", Some("peer"), Some("lead")),
            Some("message_worker")
        );
        // No record parent (orchestrator, sentinel, root worker, or a
        // claimed name with no record) never classifies as message_parent:
        // an empty or absent parent matches no target.
        assert_eq!(
            tool_for_command("send", Some("lead"), Some("")),
            Some("message_worker")
        );
        assert_eq!(
            tool_for_command("send", Some("lead"), None),
            Some("message_worker")
        );
        assert_eq!(tool_for_command("send", None, Some("lead")), Some("message_worker"));
    }
}
