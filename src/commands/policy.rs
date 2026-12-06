//! The mx tool-policy gates a restricted worker passes through, plus the
//! caller-identity helpers they resolve. The orchestrator (no identity) is
//! never restricted; records without a policy keep the unrestricted behaviour.

use super::status::STATES;
use crate::registry;
use crate::util;
use std::env;
use std::path::Path;
/// Apply this worker's mx tool policy to a `mx worker` subcommand.
pub(crate) fn enforce_worker_policy(root: &Path, sub: &str, args: &[String]) -> Result<(), String> {
    let parent = std::env::var("MX_PARENT").ok();
    enforce_worker_policy_for(root, sub, args, parent.as_deref())
}

/// The worker driving this CLI process, resolved from its tmux pane (or its
/// controlling pty) before any environment variable. See
/// `worker::caller_identity`: an unset environment must not read as "the
/// orchestrator" for a restricted worker.
pub(crate) fn caller_name(root: &Path) -> Option<String> {
    crate::worker::caller_identity(root)
}

/// The worker identity from the environment alone. MX_AGENT can disappear
/// inside a harness subagent; MX_WORKER is the stable fallback mx sets for
/// exactly that case.
pub(crate) fn env_agent() -> Option<String> {
    env::var("MX_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("MX_WORKER").ok().filter(|v| !v.trim().is_empty()))
}
/// The orchestrator (no identity) is never restricted, and records without a
/// policy keep the historical unrestricted behaviour. A restricted worker is
/// checked against its record, never its `MX_TOOLS`, and a pane whose record
/// was deleted is restricted to nothing.
/// Gate `mx objective`. Reading the shared goal is always allowed: the
/// document is world-readable inside `.mx` and the brief already
/// carries its text, so `list` and `show` hand a worker nothing it cannot
/// already see. Writing is the orchestrator's alone - rewriting the document
/// mid-flight would move the goal under a team that already read it - so a
/// restricted worker is refused outright instead of being mapped onto a tool
/// it happens to hold.
pub(crate) fn enforce_objective_policy(root: &Path, args: &[String]) -> Result<(), String> {
    let read_only = matches!(
        args.first().map(String::as_str),
        None | Some("list" | "ls" | "show" | "cat")
    );
    if read_only {
        return Ok(());
    }
    let Some(agent) = caller_name(root) else {
        return Ok(());
    };
    let Some(record) = registry::find(root, &agent)? else {
        return Ok(());
    };
    let Some(names) = record.mx_tools else {
        return Ok(());
    };
    let policy = crate::policy::ToolPolicy::from_names(names);
    if policy.is_unrestricted() {
        return Ok(());
    }
    Err(format!(
        "worker is restricted to: {} (not allowed: mx objective write; ask your parent to write it)",
        util::display_safe(&policy.describe(), false)
    ))
}

pub(crate) fn enforce_worker_policy_for(
    root: &Path,
    sub: &str,
    args: &[String],
    parent: Option<&str>,
) -> Result<(), String> {
    let Some(agent) = caller_name(root) else {
        return Ok(());
    };
    let policy = match registry::find(root, &agent)? {
        Some(record) => record
            .mx_tools
            .map(crate::policy::ToolPolicy::from_names)
            .unwrap_or_else(crate::policy::ToolPolicy::all),
        None => crate::policy::ToolPolicy::from_names(Vec::<String>::new()),
    };
    // The completion channel is not a tool a policy can take away: a worker
    // must be able to end, or a `none` worker leaves every wait blocked. The
    // command may only write the caller's own record (enforced in
    // cmd_submit_result), so opening it cannot touch a sibling.
    if matches!(sub, "submit-result" | "submit_result" | "submit") {
        return Ok(());
    }
    // Reading a status is not writing one: `mx worker status` and
    // `mx worker status NAME` look at a record and change nothing, so the
    // set_worker_status policy must not gate them. Only the two forms that
    // name a state write.
    if matches!(sub, "status") && !status_is_write(args) {
        return Ok(());
    }
    if policy.is_unrestricted() {
        return Ok(());
    }
    let describe = || util::display_safe(&policy.describe(), false);
    let tool = crate::policy::tool_for_command(sub, args.first().map(String::as_str), parent);
    let Some(tool) = tool else {
        return Err(format!(
            "mx worker {} is not allowed: it is not part of the mx tool surface (this worker may use: {})",
            util::display_safe(sub, false),
            describe()
        ));
    };
    if !policy.allows(tool) {
        return Err(format!(
            "mx worker {} is not allowed: it needs the `{}` capability (this worker may use: {})",
            util::display_safe(sub, false),
            util::display_safe(tool, false),
            describe()
        ));
    }
    if tool == "set_worker_status" && policy.status_self_only() {
        // `mx worker status NAME STATE` targets NAME; a one-word form is a
        // state for the caller. Under the socket identity, unsetting the
        // environment does not change who the caller is.
        let target = status_target(args).unwrap_or(agent.as_str());
        if target != agent {
            return Err(
                "tool set_worker_status:self does not allow setting another worker's status"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// The name a status write targets, for `set_worker_status:self`.
///
/// Only the write forms reach here — `status_is_write` exempted the read forms
/// above — so a single argument is always the self-write shorthand and has no
/// target.
fn status_target(args: &[String]) -> Option<&str> {
    match (args.first(), args.get(1)) {
        (Some(name), Some(_)) => Some(name.as_str()),
        _ => None,
    }
}

/// True when this `mx worker status` invocation writes a record: a second
/// argument (`NAME STATE`), or a lone state word from inside a worker (the
/// self-write shorthand). Everything else — no argument, or one argument that
/// is not a state — is a read.
fn status_is_write(args: &[String]) -> bool {
    match args.first() {
        Some(_) if args.len() > 1 => true,
        Some(single) => STATES.contains(&single.as_str()) && env_agent().is_some(),
        None => false,
    }
}
