use super::{unknown_worker_error, tmux_for, confirm_submitted};
use crate::registry::{can_transition, TransitionVia, Worker};
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;

/// Why a Direct/Channel write `from -> to` was refused, naming the legal
/// exit from `from` (SPEC-01 §8): `pending` leaves by approve/deny/sweep,
/// settled workers revive only by an explicit restart, and
/// `denied`/`killed` leave by no status write at all.
fn transition_refusal(from: &str, to: &str, via: TransitionVia) -> String {
    let legal_exit = match from {
        "pending" => {
            "only approve, deny or the approval sweep can move a pending worker"
        }
        "done" | "error" | "paused" => {
            "only an explicit restart can revive a done/error/paused worker"
        }
        "denied" | "killed" => "denied/killed are absorbing; no status write can move them",
        _ => "only a running/waiting worker may change status this way",
    };
    format!(
        "status transition `{}` -> `{}` refused via {via:?}: {legal_exit}",
        display_safe(from, false),
        display_safe(to, false)
    )
}

pub(crate) fn set_status(root: &Path, name: &str, status: &str) -> Result<Worker, String> {
    // One vocabulary, defined in `registry::record`: Direct/Channel writes
    // carry only the settable statuses (SPEC-01 §3.1). `killed` keeps its
    // dedicated message - it is the record of a closed session, and only
    // `mx worker kill` may write it.
    const ALLOWED: &[&str] = crate::registry::SETTABLE_STATUSES;
    if status == "killed" {
        return Err(
            "status `killed` is set by `mx worker kill NAME`; a status write cannot close the session"
                .to_string(),
        );
    }
    if !ALLOWED.contains(&status) {
        return Err(format!(
            "invalid status `{}` (use {})",
            display_safe(status, false),
            ALLOWED.join(", ")
        ));
    }
    let outcome = (|| -> Result<Worker, String> {
        let _lock = crate::registry::lock(root)?;
        let mut agent = crate::registry::find(root, name)?
            .ok_or_else(|| format!("agent `{}` does not exist", display_safe(name, false)))?;
        // Judge on the record re-read under the lock (SPEC-01 §3.5): a
        // terminal or pending worker must not be rewritten to `running`.
        if !can_transition(&agent.status, status, TransitionVia::Direct) {
            return Err(transition_refusal(&agent.status, status, TransitionVia::Direct));
        }
        agent.status = status.into();
        agent.updated = crate::util::now_secs();
        crate::registry::save(root, &agent)?;
        Ok(agent)
    })();
    match outcome {
        Ok(agent) => {
            // A channel left over from an earlier self-report would
            // otherwise be merged back on the next refresh: apply_status_channels
            // rewrites the record whenever the channel's status differs, and it
            // carries the old timestamp. The record just written wins.
            let _ = std::fs::remove_file(crate::registry::status_channel(root, name));
            Ok(agent)
        }
        Err(first) => {
            // When `.mx` is read-only to the worker, even the registry lock
            // cannot be taken. Leave the self-report in this worker's channel;
            // the host merges it on the next refresh. Only the caller's own
            // status can be reported this way: no other channel file is
            // writable.
            //
            // A refusal judged under the lock is final: never re-queue it
            // through the channel (the merge would refuse it again, but the
            // caller must hear the refusal now, not a queued success).
            if first.starts_with("status transition") {
                return Err(first);
            }
            // Judge the channel write before queueing it, on a fresh re-read
            // (SPEC-01 §8): a refused report must neither be queued nor
            // asserted in memory. The host merge re-judges on the record it
            // holds under lock, so a race here can only queue a report the
            // merge then refuses - never apply an illegal one.
            let current = crate::registry::find(root, name).ok().flatten();
            if let Some(current) = &current {
                if !can_transition(&current.status, status, TransitionVia::Channel) {
                    return Err(transition_refusal(
                        &current.status,
                        status,
                        TransitionVia::Channel,
                    ));
                }
            }
            crate::registry::write_status_channel(root, name, status).map_err(|e| {
                format!("{e} (the shared record could not be updated: {first})")
            })?;
            let mut agent = crate::registry::find(root, name)?.ok_or(first)?;
            agent.status = status.into();
            agent.updated = crate::util::now_secs();
            Ok(agent)
        }
    }
}

/// Send a prompt to a worker and mark it running, as one locked sequence.
///
/// Both the CLI `send` and the MCP message tools call this: doing
/// `find` + `send_text` + `save` by hand could resurrect a record that a
/// concurrent kill removed in between. `from` names the sender (empty for an
/// unattributed caller) so the message log tells children apart.
///
/// The sequence is locked at both ends and open in the middle: find and
/// gate under the lock, `send_text` outside it, then re-find and save
/// under a fresh lock. The open middle is what lets a broadcast run its
/// sends concurrently — `send_text` waits out a measured 100 ms Enter
/// gap, and holding the project lock across it would serialise a whole
/// fan-out. The re-find is the kill guard: a record killed while the text
/// was typing is gone when we come back, and the send reports `not
/// running` instead of saving a resurrection.
///
/// A settled worker stays settled: delivering a message to a done/error/
/// paused/killed worker does not flip it back to running, so a broadcast to
/// a finished team does not un-finish it and hang every wait.
pub(crate) fn send_as(root: &Path, name: &str, from: &str, text: &str) -> Result<Worker, String> {
    // The recipient pane is a terminal, not a data channel: strip ESC
    // sequences and C0/C1/DEL controls (including an outgoing
    // bracketed-paste terminator) via the shared sanitizer before
    // anything is typed. `\n` survives, tab is expanded to spaces and
    // `\r` is dropped (CRLF becomes LF; a lone CR neither submits nor
    // fragments). The sanitized form is used for the send, the
    // composer check and the message log, so all three name the text
    // the recipient actually got. A message that was only controls
    // sanitizes to empty and is refused like an empty one, instead of
    // pressing Enter into whatever the composer already holds.
    let text = crate::util::sanitize_terminal_text(text);
    if text.trim().is_empty() {
        return Err("message cannot be empty".to_string());
    }
    // When the state directory is read-only to the caller, the lock cannot be
    // taken. That is the shape of a worker messaging its parent: fall back
    // to a lock-free send that leaves the record alone and queues the log
    // line in the worker's maildrop (see `messages::append`).
    let locate = || -> Result<(Tmux, Box<str>, Worker), String> {
        let agent = crate::registry::find(root, name)?.ok_or_else(|| unknown_worker_error(name))?;
        // Delivery to a settled worker is legal - it must not revive it - so the
        // gate is pane liveness, not the record's status: a `done` worker whose
        // session is still up must still receive the text.
        let target = tmux_for(&agent);
        if !target.session_live(&agent.session) {
            return Err(format!(
                "worker `{}` is not running: its session has no live pane",
                display_safe(&agent.name, false)
            ));
        }
        Ok((target, agent.session.clone(), agent))
    };
    // The lock is a host-side write; a read-only caller cannot take it.
    // Either branch locates the worker, but only the locked one may save.
    let (gate, lock_free) = match crate::registry::lock(root) {
        Ok(_guard) => (locate()?, false),
        Err(_) => (locate()?, true),
    };
    // No lock held here: the 100 ms gap and the tmux forks of a fan-out
    // all overlap in this window.
    gate.0.send_text(&gate.1, &text)?;
    // tmux accepting the bytes is not the harness having submitted them: the
    // spawn path already re-checks its composer because a TUI that repaints
    // can swallow the Enter and leave the prompt parked while mx reports
    // success. The message path had no such check, so a send that landed in
    // the composer looked delivered in `message_worker`, in the message log
    // and in the sender's own transcript. One extra Enter is a no-op on an
    // empty composer, which is why the recovery is a re-press and not a
    // retype: retyping would duplicate the message when the guess is wrong.
    // Its result is propagated, not only logged: still parked after the
    // recovery Enter means delivery is not confirmed, so this `Err`
    // reaches the caller (CLI exit, MCP `isError`, broadcast failure
    // list) before the status save or message-log append below can
    // claim the send landed. The text may remain in the composer.
    confirm_submitted(&gate.0, &gate.1, &text)?;
    if lock_free {
        if let Err(e) = crate::messages::append(root, name, from, &text) {
            crate::log::warning("send", &e);
        }
        return Ok(gate.2);
    }
    let _lock = crate::registry::lock(root)?;
    let mut agent = crate::registry::find(root, name)?.ok_or_else(|| {
        // Killed while the text was typing. The text may be sitting in a
        // dead pane, but the record is gone: fail rather than resurrect.
        format!(
            "worker `{}` was removed while the message was being delivered",
            display_safe(name, false)
        )
    })?;
    if agent.session != gate.1 {
        // Some other worker now owns the name; our text landed elsewhere
        // and this record is not ours to touch.
        return Err(format!(
            "worker `{}` is not running: the name now belongs to another session",
            display_safe(name, false)
        ));
    }
    // A message to a settled worker is not a revival: done/error/paused/killed
    // are terminal, and marking one running on delivery made a broadcast to a
    // finished team un-finish every member and hang every wait. The worker may
    // do the work; it is still the one that reports the new status.
    if can_transition(&agent.status, "running", TransitionVia::Send) {
        agent.status = "running".into();
    }
    agent.updated = crate::util::now_secs();
    crate::registry::save(root, &agent)?;
    // Only a landed send is logged, and the log line lands in the same
    // locked window as the save, so a kill cannot split them.
    if let Err(e) = crate::messages::append(root, name, from, &text) {
        // The delivery happened; the log is a convenience and must not
        // fail it after the fact.
        crate::log::warning("send", &e);
    }
    Ok(agent)
}
