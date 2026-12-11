//! The mx tool-policy gates a restricted worker passes through, plus the
//! caller-identity helpers they resolve. Identity is the resolved
//! [`Caller`](crate::worker::Caller) (SPEC-02): a pane worker by its record,
//! a no-tty claimed name only when a record backs it, a pane without a
//! record restricted to nothing, and only then the orchestrator (or the
//! warned no-tty unresolved caller, DEC-C) unrestricted.

use super::status::STATES;
use crate::registry;
use crate::util;
use crate::worker::Caller;
use std::env;
use std::path::Path;

/// Resolve the caller of this CLI process once, for one gate decision.
pub(crate) fn resolved_caller(root: &Path) -> Caller {
    crate::worker::resolve_caller(root)
}

/// True when the resolved caller carries a restricted tool policy (the
/// orchestrator and every unrestricted worker do not). The spawn surface
/// uses it to filter `--no-approve`: a restricted caller, spawn-only
/// included, holds `spawn_worker` but no approve power, so it cannot waive
/// a project's `general.default_approve`; an unrestricted caller can,
/// which matches the `approve` verb passing the same gate for them.
pub(crate) fn caller_is_restricted(root: &Path, caller: &Caller) -> bool {
    !crate::worker::policy_for_caller(root, caller).is_unrestricted()
}

/// The claimed caller name for legacy consumers that have not migrated to
/// [`Caller`] yet (feedback prune, channel scoping, the send log). A pane
/// without a record returns `Some("")`: present enough that `is_some()`
/// consumers treat it as a worker (feedback prune refuses it), while
/// `unwrap_or_default()` consumers see the same empty sender as before.
/// Policy and lineage code must not use this: it cannot tell the sentinel
/// from a nameless caller.
pub(crate) fn caller_name(root: &Path) -> Option<String> {
    match resolved_caller(root) {
        Caller::Worker { name, .. } => Some(name),
        Caller::NoTty { env_name } => env_name,
        Caller::PaneWithoutRecord { .. } => Some(String::new()),
        Caller::Orchestrator => None,
    }
}

/// The parent a `send`/`message` classification must use (ID-06): the
/// `parent` field of the resolved caller's own record, never the exported
/// `MX_PARENT`. A worker that forges `MX_PARENT` therefore cannot forge the
/// `message_parent` vs `message_worker` class of its target.
pub(crate) fn caller_parent(root: &Path, caller: &Caller) -> Option<String> {
    let name = caller.effective_worker_name(root)?;
    let record = registry::find(root, &name).ok().flatten()?;
    Some(record.parent.to_string())
}

/// The worker identity from the environment alone. Retained for the
/// channel surfaces (`inbox_caller`), which are not part of ID-06: the
/// policy gate and the status shorthand no longer read it.
pub(crate) fn env_agent() -> Option<String> {
    env::var("MX_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("MX_WORKER").ok().filter(|v| !v.trim().is_empty()))
}

/// DEC-C (ID-04): a no-tty caller with no env claim is treated as the
/// orchestrator, but a mutation must never pass silently. Warn once at the
/// dispatch entry (this wrapper), naming the verb; reads stay quiet. The
/// direct gate ([`enforce_worker_policy_for`]) does not warn, so the
/// spawn commands' second gate does not double-report.
fn warn_if_unresolved_no_tty(root: &Path, caller: &Caller, sub: &str, args: &[String]) {
    if !caller.is_unresolved_no_tty() || !is_mutation(sub, args, caller, root) {
        return;
    }
    crate::log::warning(
        "policy",
        &format!(
            "mx worker {}: caller identity unresolved (no controlling tty, no MX_AGENT/MX_WORKER); treated as the orchestrator",
            util::display_safe(sub, false)
        ),
    );
}

fn is_mutation(sub: &str, args: &[String], caller: &Caller, root: &Path) -> bool {
    match sub {
        "status" => status_is_write(args, caller.effective_worker_name(root).is_some()),
        "spawn" | "new" | "start" | "spawn-team" | "spawn_team" | "team" | "restore" | "approve"
        | "deny" | "send" | "message" | "broadcast" | "restart" | "kill" | "rm" | "delete"
        | "prune" | "init" | "install" | "master" | "back" | "home" | "open" | "attach" | "go" => {
            true
        }
        _ => false,
    }
}

pub(crate) fn enforce_worker_policy(root: &Path, sub: &str, args: &[String]) -> Result<(), String> {
    let caller = resolved_caller(root);
    warn_if_unresolved_no_tty(root, &caller, sub, args);
    let parent = caller_parent(root, &caller);
    enforce_worker_policy_for(root, sub, args, &caller, parent.as_deref())
}

/// Gate `mx objective`. Reading the shared goal is always allowed: the
/// document is world-readable inside `.mx` and the brief already
/// carries its text, so `list` and `show` hand a worker nothing it cannot
/// already see. Writing is the orchestrator's alone - rewriting the document
/// mid-flight would move the goal under a team that already read it - so a
/// restricted worker is refused outright instead of being mapped onto a tool
/// it happens to hold. A claimed name with no record and a pane without a
/// record are refused too (SPEC-02 §4), where the old gate let them pass.
pub(crate) fn enforce_objective_policy(root: &Path, args: &[String]) -> Result<(), String> {
    let read_only = matches!(
        args.first().map(String::as_str),
        None | Some("list" | "ls" | "show" | "cat")
    );
    if read_only {
        return Ok(());
    }
    let caller = resolved_caller(root);
    if caller.is_unresolved_no_tty() {
        crate::log::warning(
            "policy",
            "mx objective write: caller identity unresolved (no controlling tty, no MX_AGENT/MX_WORKER); treated as the orchestrator",
        );
        return Ok(());
    }
    if matches!(caller, Caller::Orchestrator) {
        return Ok(());
    }
    let policy = crate::worker::policy_for_caller(root, &caller);
    if policy.is_unrestricted() {
        return Ok(());
    }
    Err(format!(
        "worker is restricted to: {} (not allowed: mx objective write; ask your parent to write it); {}",
        util::display_safe(&policy.describe(), false),
        crate::policy::DenialCode::ObjectiveWriteNotAllowed.line(
            "only the orchestrator may write the objective; ask your parent to write it"
        )
    ))
}

pub(crate) fn enforce_worker_policy_for(
    root: &Path,
    sub: &str,
    args: &[String],
    caller: &Caller,
    parent: Option<&str>,
) -> Result<(), String> {
    let policy = crate::worker::policy_for_caller(root, caller);
    let effective = caller.effective_worker_name(root);
    // The completion channel is not a tool a policy can take away: a worker
    // must be able to end, or a `none` worker leaves every wait blocked. The
    // command may only write the caller's own record (enforced in
    // cmd_submit_result), so opening it cannot touch a sibling. The
    // exemption holds for a resolved worker (pane, or a no-tty claim a
    // record backs) and for the orchestrator naming a worker; a pane
    // without a record and a claimed name with no record fall through to
    // the empty policy and are refused (SPEC-02 §4).
    if matches!(sub, "submit-result" | "submit_result" | "submit") {
        // `effective` also covers a no-tty env claim a record backs
        // (resolved as Worker via EnvFallback): a `none` worker reached
        // that way must still be able to end (see the module comment).
        if effective.is_some() {
            return Ok(());
        }
        match caller {
            Caller::Orchestrator | Caller::NoTty { env_name: None } => return Ok(()),
            _ => {}
        }
    }
    // Reading a status is not writing one: `mx worker status` and
    // `mx worker status NAME` look at a record and change nothing, so the
    // set_worker_status policy must not gate them. Only the two forms that
    // name a state write.
    if matches!(sub, "status") && !status_is_write(args, effective.is_some()) {
        return Ok(());
    }
    if policy.is_unrestricted() {
        return Ok(());
    }
    let describe = || util::display_safe(&policy.describe(), false);
    let tool = crate::policy::tool_for_command(sub, args.first().map(String::as_str), parent);
    let Some(tool) = tool else {
        // A1-3: same `[code] alternative` segment the MCP surface prints
        // for a refusal, appended after the historical sentence (tests
        // pin `is not allowed` / `may use:`), exit status unchanged.
        return Err(format!(
            "mx worker {} is not allowed: it is not part of the mx tool surface (this worker may use: {}); {}",
            util::display_safe(sub, false),
            describe(),
            crate::policy::DenialCode::CommandNotInToolSurface
                .line(&policy.allowlist_hint())
        ));
    };
    if !policy.allows(tool) {
        // The coded segment is the MCP gate's verbatim: same code, same
        // alternative (allowlist, completion channel, status redirect).
        let hint = policy
            .denial_hint(tool)
            .unwrap_or_else(|| policy.allowlist_hint());
        return Err(format!(
            "mx worker {} is not allowed: it needs the `{}` capability (this worker may use: {}); {}",
            util::display_safe(sub, false),
            util::display_safe(tool, false),
            describe(),
            crate::policy::DenialCode::ToolNotAllowed.line(&hint)
        ));
    }
    if tool == "set_worker_status" && policy.status_self_only() {
        // `mx worker status NAME STATE` targets NAME; a one-word form is a
        // state for the caller. The caller is the resolved worker (pane
        // first), never `MX_AGENT` from the environment (ID-06).
        let Some(agent) = effective.as_deref() else {
            return Err(crate::policy::status_self_denial());
        };
        let target = status_target(args).unwrap_or(agent);
        if target != agent {
            return Err(crate::policy::status_self_denial());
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
/// argument (`NAME STATE`), or a lone state word from inside a resolved
/// worker (the self-write shorthand). Everything else — no argument, or one
/// argument that is not a state — is a read.
fn status_is_write(args: &[String], has_resolved_caller: bool) -> bool {
    match args.first() {
        Some(_) if args.len() > 1 => true,
        Some(single) => STATES.contains(&single.as_str()) && has_resolved_caller,
        None => false,
    }
}
