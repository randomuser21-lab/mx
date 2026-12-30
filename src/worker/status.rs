use super::{confirm_submitted_pane, tmux_for, unknown_worker_error, Screen};
use crate::registry::{can_transition, TransitionVia, Worker};
use crate::util::display_safe;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Why a Direct/Channel write `from -> to` was refused, naming the legal
/// exit from `from` (SPEC-01 §8): `pending` leaves by approve/deny/sweep,
/// settled workers revive by a message sent to them or by a restart, and
/// `denied`/`killed` leave by no status write at all.
fn transition_refusal(from: &str, to: &str, via: TransitionVia) -> String {
    let legal_exit = match from {
        "pending" => "only approve, deny or the approval sweep can move a pending worker",
        "done" | "error" | "paused" => {
            "only `mx worker send` or a restart can reopen a done/error/paused worker"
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
        let mut agent =
            crate::registry::find(root, name)?.ok_or_else(|| unknown_worker_error(name))?;
        // Judge on the record re-read under the lock (SPEC-01 §3.5): a
        // terminal or pending worker must not be rewritten to `running`.
        if !can_transition(agent.reported_status(), status, TransitionVia::Direct) {
            return Err(transition_refusal(
                &agent.status,
                status,
                TransitionVia::Direct,
            ));
        }
        agent.status = status.into();
        agent.turn_failures = 0;
        agent.updated = crate::util::now_secs();
        agent.clear_launch_marks(status == "done");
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
                if !can_transition(current.reported_status(), status, TransitionVia::Channel) {
                    return Err(transition_refusal(
                        &current.status,
                        status,
                        TransitionVia::Channel,
                    ));
                }
            }
            crate::registry::write_status_channel(root, name, status)
                .map_err(|e| format!("{e} (the shared record could not be updated: {first})"))?;
            let mut agent = crate::registry::find(root, name)?.ok_or(first)?;
            agent.status = status.into();
            agent.updated = crate::util::now_secs();
            Ok(agent)
        }
    }
}

/// File name of the per-session pane send lock for `session`:
/// session names are `[A-Za-z0-9._-]` slugs in practice, but a record
/// can carry anything, so every other byte is `%XX`-escaped. That
/// keeps a crafted session (`../../etc`) from turning the lock path
/// into a traversal, and distinct sessions never collide on one lock
/// file (a false share would only serialise, but a false split would
/// silently drop the serialisation T5 exists to provide).
fn pane_lock_name(session: &str) -> String {
    let mut name = String::with_capacity(session.len());
    for byte in session.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                name.push(char::from(byte));
            }
            _ => {
                let _ = write!(name, "%{byte:02X}");
            }
        }
    }
    name
}

/// Directory holding the per-session pane send locks, beside the
/// registry lock under the project state dir, so every sender to a
/// pane (host, CLI, worker, dashboard) contends on the same flock.
fn pane_send_lock_dir(root: &Path) -> PathBuf {
    crate::util::project_state_dir(root).join("send-locks")
}

/// Take the flock serialising sends to one pane, keyed by
/// `socket + session`: the same tmux session name exists on several
/// servers, and typing must not cross them. The returned file is the
/// guard: dropping it releases the lock. Acquisition is bounded by
/// `util::lock_file` (10 s), and every failure is an `Err` saying
/// the message was not sent — there is no lock-free fallback, because
/// typing without the lock is exactly the merge this lock exists to
/// prevent.
pub(crate) fn acquire_pane_send_lock(
    root: &Path,
    socket: &str,
    session: &str,
) -> Result<std::fs::File, String> {
    // An empty socket is the pre-migration shared server, which every
    // tmux call drives as `-L default` (`Tmux::for_record`); keying the
    // lock the same way keeps one lock per effective server.
    let socket = if socket.trim().is_empty() {
        "default"
    } else {
        socket.trim()
    };
    let shown = display_safe(&format!("{socket}/{session}"), false);
    let dir = pane_send_lock_dir(root);
    crate::util::ensure_dir(&dir).map_err(|e| {
        format!(
            "cannot lock the pane send lock for session `{shown}` (cannot create {}: {}); message not sent",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let path = dir.join(format!(
        "{}.lock",
        pane_lock_name(&format!("{socket}\t{session}"))
    ));
    crate::util::lock_path(&path).map_err(|e| {
        format!(
            "cannot lock the pane send lock for session `{shown}` ({}: {}); message not sent",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}

/// `mx worker send`: type a message into a worker and mark it running.
///
/// A settled worker (`done`, `error`, `paused`) is reopened: it is being asked
/// for another turn, and only a running worker can report that turn, make
/// `wait` wait for it and run the finish hook at its end.
pub(crate) fn send_as(root: &Path, name: &str, from: &str, text: &str) -> Result<Worker, String> {
    deliver(root, name, from, text, true)
}

/// One target of `mx worker broadcast`: like [`send_as`], but a settled worker
/// stays settled, so that a word to a finished team does not un-finish it and
/// hang every wait.
pub(crate) fn send_without_reopening(
    root: &Path,
    name: &str,
    from: &str,
    text: &str,
) -> Result<Worker, String> {
    deliver(root, name, from, text, false)
}

/// The record a message put to work, for the case that it does not arrive.
struct Reopened {
    before: Worker,
    after: Worker,
    /// When the turn of `before` began.
    since: u64,
}

/// Mark a worker `running` for the message it is about to get, under the
/// registry lock. This comes before the typing: a harness that answers at once
/// reports its result while the message is still being checked, and only a
/// running worker can report. `Ok(None)` when its status does not change.
fn put_to_work(root: &Path, located: &Worker, reopen: bool) -> Result<Option<Reopened>, String> {
    let _lock = crate::registry::lock(root)
        .map_err(|e| format!("cannot lock the worker registry ({e}); message not sent"))?;
    let mut before = same_worker(root, located)?;
    // A report still queued in the status channel is older than this message:
    // land it now, so it is not taken for an answer to the message.
    crate::registry::merge_status_channels_into(root, std::slice::from_mut(&mut before), false);
    // What a restart may revive, a message to that one worker may too.
    let runs = can_transition(&before.status, "running", TransitionVia::Send)
        || (reopen && can_transition(&before.status, "running", TransitionVia::Restart));
    // A worker that is running already is left alone: a newer `updated` would
    // only outrank a report another process is merging right now.
    if !runs || &*before.status == "running" {
        return Ok(None);
    }
    let since = crate::registry::events::turn_began(root, &before);
    let mut after = before.clone();
    after.status = "running".into();
    after.turn_failures = 0;
    after.updated = crate::util::now_secs();
    crate::registry::save(root, &after)?;
    Ok(Some(Reopened {
        before,
        after,
        since,
    }))
}

/// Take [`put_to_work`] back when the message did not arrive, unless anything
/// happened to the record since: a report stands.
fn back_to_rest(root: &Path, reopened: &Reopened) {
    let undo = || -> Result<(), String> {
        let _lock = crate::registry::lock(root)?;
        let Some(mut live) = crate::registry::find(root, &reopened.after.name)? else {
            return Ok(());
        };
        crate::registry::merge_status_channels_into(root, std::slice::from_mut(&mut live), false);
        let untouched =
            crate::registry::to_json(&live) == crate::registry::to_json(&reopened.after);
        if untouched && crate::registry::replace_quietly(root, &reopened.after, &reopened.before)? {
            crate::registry::events::record_undone(root, &reopened.before, reopened.since);
        }
        Ok(())
    };
    if let Err(e) = undo() {
        crate::log::warning(
            "send",
            &format!(
                "worker `{}` stays `running` although the message did not arrive: {}",
                display_safe(&reopened.after.name, false),
                display_safe(&e, false)
            ),
        );
    }
}

/// The record of `located` as it is now, or why the message is not for it.
fn same_worker(root: &Path, located: &Worker) -> Result<Worker, String> {
    let name = display_safe(&located.name, false);
    let live = crate::registry::find(root, &located.name)?.ok_or_else(|| {
        format!("worker `{name}` was removed while the message was being delivered")
    })?;
    if !located.same_incarnation(&live) {
        // Some other worker now owns the name.
        return Err(format!(
            "worker `{name}` is not running: the name now belongs to another session"
        ));
    }
    Ok(live)
}

/// Type a message and save what it does to the record, as one locked sequence.
///
/// Doing `find` + `send_text` + `save` by hand could resurrect a record that a
/// concurrent kill removed in between. `from` names the sender (empty for an
/// unattributed caller) so the message log tells children apart.
///
/// T5 (comm09-races P1-1, comm04) — the typing window is serialised
/// per pane and addressed by incarnation, not by session name:
///
/// - The registry lock is probed first and dropped before typing, so
///   a broadcast to *different* panes still overlaps its measured
///   100 ms Enter gaps, while a caller that cannot take the lock at
///   all (a read-only state dir) fails before typing. There is no
///   lock-free fallback returning `Ok` on a snapshot: lock failure
///   is an honest `Err` and nothing is typed.
/// - A per-session flock (`send-locks/<session>.lock`, bounded by the
///   registry lock's 10 s) is then held across locate, type+Enter,
///   the composer confirm and the log append, so two senders to the
///   same pane can never merge their texts into one composer line.
/// - The pane is located by its immutable tmux `pane_id` (`%N`),
///   re-verified before typing and again after the confirm (same id,
///   still alive). A restart/respawn in either window changes the
///   incarnation: the send returns `Err` with no keystroke to the
///   new pane, no status save and no message-log line claiming a
///   delivery. Text typed by `pane_id` also stops resolving once
///   that pane is gone, so the tmux call itself fails honestly.
/// - The last step re-finds the record under the registry lock and
///   requires the same incarnation (session + created + incarnation token) it
///   located: a record killed, restarted or replaced -- even in the
///   same second, under the same session -- while typing is an `Err`,
///   never a resurrection.
///
/// The status is written before the text (see [`put_to_work`]) and not again
/// after it: a report that lands meanwhile may already be the answer.
fn deliver(
    root: &Path,
    name: &str,
    from: &str,
    text: &str,
    reopen: bool,
) -> Result<Worker, String> {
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
    let snapshot = crate::registry::find(root, name)?.ok_or_else(|| unknown_worker_error(name))?;
    // Delivery to a settled worker is legal, so the
    // gate is pane liveness, not the record's status: a `done` worker whose
    // session is still up must still receive the text. The gate itself is
    // `locate_pane` below, under the pane lock.
    let target = tmux_for(&snapshot);
    let session = snapshot.session.clone();
    // Probe the registry lock before anything is typed, then drop it:
    // holding it across the typing window would serialise a whole
    // broadcast fan-out, but a caller that cannot take it at all must
    // hear that now, not after its text landed. No lock-free `Ok`.
    {
        let _probe = crate::registry::lock(root)
            .map_err(|e| format!("cannot lock the worker registry ({e}); message not sent"))?;
    }
    // Held to the end: locate, status, type+Enter, the composer confirm, the
    // post-send verify and the log append are one serialised sequence for this
    // pane.
    let _pane_guard = acquire_pane_send_lock(root, &target.socket, &session)?;
    // Re-read the identity under the pane lock: while this sender
    // waited for the lock, the record may have been killed or the
    // name reused by a successor. Reads are atomic renames, so this
    // is a current snapshot; the incarnation checks around the
    // typing window catch a change that lands after it.
    let current = same_worker(root, &snapshot)?;
    if current.is_starting() {
        // The pane is still the inert placeholder, or not there at all.
        return Err(format!(
            "worker `{}` is still starting; message not sent, retry in a moment",
            display_safe(name, false)
        ));
    }
    let located = target
        .locate_pane(&session)
        .map_err(|e| format!("worker `{}` is not running: {e}", display_safe(name, false)))?;
    let reopened = put_to_work(root, &snapshot, reopen)?;
    let typed = type_and_confirm(&target, &session, &located.pane_id, &text);
    if let (Err(_), Some(reopened)) = (&typed, &reopened) {
        back_to_rest(root, reopened);
    }
    typed?;
    let _lock = crate::registry::lock(root).map_err(|e| {
        format!("cannot lock the worker registry ({e}); message delivery not saved")
    })?;
    // Killed or replaced while the text was typing: the text may be sitting in
    // a dead pane, and this record is not ours to touch.
    let mut agent = same_worker(root, &snapshot)?;
    // A message to everybody is not the task.
    if agent.clear_launch_marks(reopen) {
        crate::registry::save(root, &agent)?;
    }
    if reopen && &*agent.status == "running" {
        crate::registry::events::record_reopened(root, &agent, "running");
    }
    // Only a landed send is logged, and the log line lands in the same
    // locked window as the check above, so a kill cannot split them.
    if let Err(e) = crate::messages::append(root, name, from, &text) {
        // The delivery happened; the log is a convenience and must not
        // fail it after the fact.
        crate::log::warning("send", &e);
    }
    Ok(agent)
}

/// Type `text` into the located pane, submit it, and check that it went out of
/// the composer of the same pane.
fn type_and_confirm(
    target: &crate::tmux::Tmux,
    session: &str,
    pane_id: &str,
    text: &str,
) -> Result<(), String> {
    let before = Screen::of_pane(target, pane_id);
    // Re-verify the incarnation immediately before typing: a
    // restart/respawn since the locate changed the pane id, and the
    // text must not be typed into the successor.
    target.verify_pane_incarnation(session, pane_id)?;
    target.send_text_to_pane(pane_id, text)?;
    // tmux accepting the bytes is not the harness having submitted them: the
    // spawn path already re-checks its composer because a TUI that repaints
    // can swallow the Enter and leave the prompt parked while mx reports
    // success. The message path had no such check, so a send that landed in
    // the composer looked delivered in `mx worker send`, in the message log
    // and in the sender's own transcript. One extra Enter is a no-op on an
    // empty composer, which is why the recovery is a re-press and not a
    // retype: retyping would duplicate the message when the guess is wrong.
    // Its result is propagated, not only logged: still parked after the
    // recovery Enter means delivery is not confirmed, so this `Err`
    // reaches the caller (CLI exit, broadcast failure list) before the
    // message-log append can claim the send landed.
    // The text may remain in the composer.
    confirm_submitted_pane(target, pane_id, session, &before, text)?;
    // Post-send verify: the incarnation that received the text is
    // still the pane on the server. A respawn during the typing
    // window breaks the equality, and the send fails honestly
    // instead of reporting a delivery to a pane that no longer
    // exists (the text may have reached the dying pane; it is not
    // confirmed delivered to the worker named).
    target
        .verify_pane_incarnation(session, pane_id)
        .map_err(|e| format!("{e}; delivery to the located pane is not confirmed"))
}

#[cfg(test)]
mod tests {
    use super::pane_lock_name;

    /// T5: the pane send-lock file name escapes anything outside the
    /// session-slug charset, so a crafted session name cannot make
    /// the lock path traverse out of `send-locks/`, and distinct
    /// sessions keep distinct lock files.
    #[test]
    fn pane_lock_name_escapes_non_slug_bytes() {
        assert_eq!(pane_lock_name("mx-lead"), "mx-lead");
        assert_eq!(pane_lock_name("a/b"), "a%2Fb");
        assert_eq!(pane_lock_name("a b:c"), "a%20b%3Ac");
        assert_ne!(pane_lock_name("a/b"), pane_lock_name("a%2Fb"));
        // The lock key is `socket\tsession`: the tab is escaped, so the
        // same session name on two servers never shares one lock file.
        assert_ne!(pane_lock_name("s1\tmx-lead"), pane_lock_name("s2\tmx-lead"));
    }
}
