use super::is_terminal_status;
use super::missing_harness_hint;
use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;
use std::time::Duration;

/// Combine a primary failure with a rollback that could not complete.
///
/// The primary error stays first and is what the caller returns — a
/// failed rollback never replaces it — but the rollback outcome is
/// appended to the message and logged, so a half-restored record or a
/// session that could not be closed is visible instead of silent
/// (LC-09). `rollback` is the outcome clause: `failed: <error>` when the
/// restoring write itself errored, `skipped: <reason>` when a
/// conditional write declined because the name now belongs to a newer
/// record.
pub(crate) fn combined_error(scope: &str, action: &str, primary: &str, rollback: &str) -> String {
    let note = format!("rollback of {action} {rollback}");
    crate::log::warning(
        scope,
        &format!("{note}; primary error: {}", display_safe(primary, false)),
    );
    format!("{primary} ({note})")
}

/// Create the session for a record that is already saved, and return that
/// record without its `starting` mark.
///
/// The caller must have written the record and released the registry lock: the
/// launch below starts the harness process and can block for seconds, and the
/// flock must not cover it. A launch that fails leaves no session and puts the
/// `previous` record back, or none for a first launch.
#[expect(
    clippy::too_many_arguments,
    reason = "the launch argument list is the tmux/env contract; a struct would only move the names one screen away"
)]
pub(crate) fn start_session(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    harness: &crate::config::Harness,
    session: &str,
    dir: &Path,
    command: &str,
    envs: &[(String, String)],
    agent: &Worker,
    previous: Option<&Worker>,
) -> Result<Worker, String> {
    // Private to mx: an oversized launch waits here for the pane to read it.
    let script_dir = crate::util::project_state_dir(root).join("launch");
    let dir = dir.to_str().unwrap_or("");
    if let Err(e) = tmux.new_session(session, dir, command, envs, &script_dir) {
        // A pane shell reports a missing binary as "sh: 1: claude: not found",
        // which names neither the harness nor what is installed. Turn that one
        // case into the mx-level error `mx doctor` already knows how to state.
        let available: Vec<String> = cfg.enabled_harnesses().map(|h| h.name.clone()).collect();
        let detail = missing_harness_hint(&e, harness, root, &available)
            .unwrap_or_else(|| format!("cannot create tmux session: {}", display_safe(&e, false)));
        if left_running(root, tmux, session, agent, &e) {
            // Without its record nothing would ever show or stop that harness.
            let name = display_safe(&agent.name, false);
            return Err(format!(
                "{detail}; its session may still be running, so worker `{name}` was kept: close it with `mx worker kill {name} --forget`"
            ));
        }
        return Err(undo_launch(root, agent, previous, &detail));
    }
    // The record was written before the lock was released, so a concurrent
    // `kill` may have removed it while the session was starting. A session no
    // record tracks is worse than a failed spawn: close it and say so. A
    // record that is still ours but already terminal (a kill that only marked
    // it, a denied approval) is the same leak in a quieter form: the harness
    // is live behind a record that says the worker is finished.
    let mut settled = None;
    let started = crate::registry::update(root, agent, |live| {
        if is_terminal_status(&live.status) {
            settled = Some(live.status.clone());
            return false;
        }
        live.launch.starting = None;
        true
    });
    let (primary, what) = match started {
        Ok(Some(started)) => {
            // A refresh may have logged the end of the session this launch
            // replaces. The same incarnation is running again, and without this
            // event its real end would look like a repeat.
            if previous.is_some() {
                crate::registry::events::record_transition(root, &started, "exited", None);
            }
            return Ok(started);
        }
        // A registry error says nothing about the record: keep the session.
        // The mark expires by itself.
        Err(e) => {
            crate::log::warning("spawn", &display_safe(&e, false));
            return Ok(agent.clone());
        }
        Ok(None) => match settled {
            Some(status) => (
                format!(
                    "worker `{}` was settled ({}) while it was starting",
                    display_safe(&agent.name, false),
                    display_safe(&status, false)
                ),
                "close the settled session",
            ),
            None => (
                format!(
                    "worker `{}` was removed while it was starting",
                    display_safe(&agent.name, false)
                ),
                "close the untracked session",
            ),
        },
    };
    // Closing the session is part of the failure report: if tmux refuses, say
    // so next to the primary error instead of dropping it (LC-09).
    Err(match tmux.kill_session(session) {
        Ok(()) => primary,
        Err(rb) => combined_error(
            "launch rollback",
            what,
            &primary,
            &format!("failed: {}", display_safe(&rb, false)),
        ),
    })
}

/// Whether the session of a failed launch may still run, after one more try to
/// close it: a tmux that timed out may have done its part all the same.
fn left_running(root: &Path, tmux: &Tmux, session: &str, agent: &Worker, error: &str) -> bool {
    // That session, or by now that name, belongs to somebody else.
    let ours = matches!(
        crate::registry::find(root, &agent.name),
        Ok(Some(live)) if live.same_incarnation(agent)
    );
    if !ours || error.contains("duplicate session") {
        return false;
    }
    match tmux.session_state(session) {
        Ok(false) => false,
        Ok(true) => tmux.kill_session(session).is_err(),
        // A server that does not answer proves nothing. Any other failure is a
        // server that is not there, and never was for this launch.
        Err(e) => e.contains("timed out"),
    }
}

/// Take back the record of a launch that failed: put `previous` in its place,
/// or remove it when there was none. Returns `detail`, the launch error, with
/// what the rollback could not do.
///
/// Only the record this launch wrote is touched (LC-04). One that a concurrent
/// `kill` removed or settled in the meantime stays as that kill left it.
pub(crate) fn undo_launch(
    root: &Path,
    agent: &Worker,
    previous: Option<&Worker>,
    detail: &str,
) -> String {
    let action = if previous.is_some() {
        "restore the previous record"
    } else {
        "remove the failed launch record"
    };
    let undo = || -> Result<Option<&str>, String> {
        let _lock = crate::registry::lock(root)?;
        let Some(live) = crate::registry::find(root, &agent.name)? else {
            return Ok(Some("the worker was removed while launching"));
        };
        if !live.same_incarnation(agent) {
            return Ok(Some("a new record now owns the name"));
        }
        if is_terminal_status(&live.status) {
            return Ok(Some("the worker was closed while launching"));
        }
        match previous {
            Some(previous) => crate::registry::save_if_identity(root, agent, previous)?,
            None => crate::registry::remove_if_identity(root, agent)?,
        };
        Ok(None)
    };
    match undo() {
        Ok(None) => detail.to_string(),
        Ok(Some(why)) => combined_error(
            "launch rollback",
            action,
            detail,
            &format!("skipped: {why}"),
        ),
        Err(e) => combined_error(
            "launch rollback",
            action,
            detail,
            &format!("failed: {}", display_safe(&e, false)),
        ),
    }
}

/// Apply the post-session touches and collect their warnings.
///
/// This adds the status hint, binds the return key, and — for a harness whose
/// CLI refuses a positional prompt — types the task into the pane. The task is
/// skipped on a resume: the saved conversation already contains the original
/// task, and typing it again would duplicate it.
#[expect(
    clippy::too_many_arguments,
    reason = "the launch argument list is the tmux/env contract; a struct would only move the names one screen away"
)]
pub(crate) fn post_session_warnings(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    session: &str,
    orchestrator: &str,
    kind: &'static crate::harness::Builtin,
    task: &str,
    resume: bool,
    fresh: bool,
    brief_text: &str,
    harness_name: &str,
    worker_name: &str,
) -> Vec<String> {
    let mut warnings = Vec::new();
    // The status hint, the prefix return-key binding and (for free-pi) extended
    // keys are independent session options, so they ride one chained tmux
    // invocation instead of three forks. The hint and extended keys are
    // best-effort; only a failed return-key binding is worth a warning.
    let hint = if cfg.general.status_hint {
        Some(if orchestrator.is_empty() {
            "  mx | harness session".to_string()
        } else if cfg.general.return_key.trim().is_empty() {
            format!("  mx | return: {orchestrator}")
        } else {
            format!(
                "  mx | prefix {} returns to {}",
                cfg.general.return_key.trim(),
                orchestrator
            )
        })
    } else {
        None
    };
    let return_key = (!orchestrator.is_empty() && !cfg.general.return_key.trim().is_empty())
        .then(|| (cfg.general.return_key.trim(), orchestrator));
    let extended_keys = kind.needs_extended_keys();
    if let Err(e) = tmux.configure_session(session, hint.as_deref(), return_key, extended_keys) {
        warnings.push(format!(
            "could not bind tmux return key: {}",
            display_safe(&e, false)
        ));
    }
    // A harness whose CLI refuses a positional prompt gets its task typed into
    // the pane instead. Skipped on a resume: the saved conversation already
    // contains the original task, and typing it again would duplicate it.
    if kind.task_delivery() == crate::harness::TaskDelivery::Keys
        && !task.is_empty()
        && (!resume || fresh)
    {
        let text = if brief_text.trim().is_empty() {
            task.to_string()
        } else {
            format!("{}\n\nYour first task:\n{}", brief_text.trim_end(), task)
        };
        match deliver_task_by_keys(root, tmux, session, &text, kind, worker_name) {
            Ok(mut notes) => warnings.append(&mut notes),
            Err(e) => {
                // A task that never reached the pane is a failed spawn, not a
                // cosmetic warning: the worker would sit at its prompt with no
                // task while the launch reported success. Log it as an error
                // (project rule: failures go through `log`) and keep it in the
                // spawn report, which prints it and puts it in the JSON.
                let message = format!(
                    "could not type the task into `{}`: {}",
                    display_safe(harness_name, false),
                    display_safe(&e, false)
                );
                crate::log::error("spawn", &message);
                warnings.push(message);
            }
        }
    }
    warnings
}

/// Type a task into a harness that has no prompt argument.
///
/// Keys sent before the TUI switches the terminal to raw mode are echoed to the
/// shell and lost, and there is no readiness signal to wait for. This waits for
/// the pane to paint, then for it to go quiet, and sends anyway after a bounded
/// grace period: a harness that animates its splash screen must not stall the
/// spawn forever.
///
/// The brief makes this the biggest paste mx sends. free-pi applies a bracketed
/// paste asynchronously and dropped the Enter that followed one, so the task
/// stayed parked in the composer; the wide gap and the confirming second Enter
/// (an empty composer ignores it) are what make the launch deliver itself.
///
/// The typing window runs under the same per-pane flock the message path
/// (`send_as`) holds, keyed by socket + session: a concurrent send to the
/// newborn pane would otherwise merge its text into the task's composer line.
/// On acquiring the lock the record is re-read: a worker that was killed or
/// settled while this launch waited must not receive the task behind a
/// success report about the worker that was located.
pub(crate) fn deliver_task_by_keys(
    root: &Path,
    tmux: &Tmux,
    session: &str,
    text: &str,
    kind: &'static crate::harness::Builtin,
    worker_name: &str,
) -> Result<Vec<String>, String> {
    let _pane_guard = super::acquire_pane_send_lock(root, &tmux.socket, session)?;
    // Re-read the record under the pane lock: while this launch waited for
    // it, the worker may have been killed or settled; the fresh record is
    // also the same-incarnation gate (`send_as` re-reads the same way).
    match crate::registry::find(root, worker_name) {
        Ok(Some(current)) if is_terminal_status(&current.status) => {
            return Err(format!(
                "worker `{}` was settled ({}) while its task was being typed; nothing typed",
                display_safe(worker_name, false),
                display_safe(&current.status, false)
            ));
        }
        // A removed record or a read error says nothing new: the task goes
        // to the pane that was just created for it either way.
        _ => {}
    }
    wait_for_pane_ready(tmux, session);
    // free-pi's `extended-keys` is set by `configure_session` at launch (it is
    // best-effort and only needs to be on before the TUI paints), so it is not
    // a separate fork here.
    // Newlines travel as one bracketed paste. That is the readable form, but a
    // harness that cannot finish a paste would never see the Enter. A
    // one-line payload too long for a single `send-keys` is still pasted, just
    // without the bracketed markers: `Tmux::type_text` routes anything over
    // `SEND_KEYS_MAX_BYTES` through a tmux buffer (tmux rejects an oversized
    // command with "command too long").
    let payload = if kind.multiline_keys() {
        text.to_string()
    } else {
        collapse_to_one_line(text)
    };
    // The task is typed into the pane, so it is data rather than keys:
    // strip ESC/C0 (including an outgoing bracketed-paste terminator)
    // exactly as the message path does. `composer_holds` below compares
    // this sanitized form against a sanitized capture, so the retry
    // check sees the text the recipient actually got.
    let payload = crate::util::sanitize_terminal_text(&payload);
    tmux.type_text(session, &payload)?;
    wait_for_pane_quiet(tmux, session, Duration::from_millis(2000));
    // free-pi drops the first Enter it receives after painting its TUI, and a
    // layout-based "did it send?" probe is unreliable on a screen that rotates
    // an ad and a credit counter. Press a measured number of times instead: the
    // editor discards a control character it cannot bind, and an empty composer
    // ignores Enter, so the presses after a successful submit change nothing.
    let presses = kind.submit_presses();
    for press in 0..presses {
        if press > 0 {
            std::thread::sleep(Duration::from_millis(1100));
        }
        tmux.press_enter(session)?;
    }
    // The blind burst covers the measured ~7 s window, but free-pi can keep
    // relaunching itself past it: the task then sits in the composer while mx
    // reports a successful spawn and `mx worker wait` never resolves. Recover
    // the way an operator would - retype and submit once - but only when the
    // text is still visible on the input line.
    if kind.task_delivery() == crate::harness::TaskDelivery::Keys
        && composer_holds(tmux, session, &payload)
    {
        let note = format!(
            "task still parked in `{}` after {} submit presses; retrying once",
            crate::util::display_safe(session, false),
            presses
        );
        std::thread::sleep(Duration::from_millis(1100));
        tmux.type_text(session, &payload)?;
        std::thread::sleep(Duration::from_millis(100));
        tmux.press_enter(session)?;
        // The note belongs in the spawn report (and its JSON), not only in the
        // project log: a caller parsing stdout must see the retry it paid for.
        return Ok(vec![note]);
    }
    Ok(Vec::new())
}

/// True when the tail of the task is still on the pane's input line. Only the
/// last non-empty line is checked: a wrapped long prompt keeps its last
/// characters at the cursor, while free-pi rotates an ad and a credit counter
/// elsewhere on the screen.
pub(crate) fn composer_holds(tmux: &Tmux, session: &str, payload: &str) -> bool {
    composer_holds_capture(tmux.capture(session, 12), payload)
}

/// `composer_holds` for one pane addressed by its immutable
/// `pane_id` (`%N`): the check reads the incarnation the caller
/// located, not a session's successor pane.
pub(crate) fn composer_holds_pane(tmux: &Tmux, pane_id: &str, payload: &str) -> bool {
    composer_holds_capture(tmux.capture_pane(pane_id, 12), payload)
}

fn composer_holds_capture(capture: Result<String, String>, payload: &str) -> bool {
    let tail = task_tail(payload);
    if tail.trim().is_empty() {
        return false;
    }
    let Ok(capture) = capture else {
        return false;
    };
    crate::util::sanitize_terminal_text(&capture)
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.contains(&tail))
}

/// Re-press Enter once when the message is still sitting on the pane's input
/// line, and record it: a send that only reached the composer must not be
/// reported as delivered. No retype — an extra Enter on an empty composer is
/// ignored by every harness, while a second copy of the text would be a real
/// duplicate if `composer_holds_pane` guessed wrong from a transcript echo.
///
/// The outcome is returned, not only logged: when the text is still on the
/// input line after the re-press, or the re-press itself failed, the caller
/// must not affirm delivery. `send_as` propagates this `Err` before any
/// status save or message-log append, so `send` and `broadcast` answer
/// honestly instead of reporting a parked message as sent. The text may still be sitting in the composer; the error says
/// delivery is not confirmed rather than claiming the text was lost.
///
/// Pane-addressed: targeted by its immutable `pane_id` (`%N`), so the
/// composer probe and the recovery Enter both land in the incarnation
/// the caller located. `session` only names the worker in the outcome
/// (log and error text); targeting is by pane id alone. Same honest
/// outcome: still parked after the recovery Enter is an `Err`, never a
/// logged-only `Ok`.
pub(crate) fn confirm_submitted_pane(
    tmux: &Tmux,
    pane_id: &str,
    session: &str,
    payload: &str,
) -> Result<(), String> {
    confirm_submitted_inner(
        session,
        &|| composer_holds_pane(tmux, pane_id, payload),
        &|| tmux.press_enter_to_pane(pane_id),
    )
}

fn confirm_submitted_inner(
    session: &str,
    composer_holds: &dyn Fn() -> bool,
    press_enter: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    if !composer_holds() {
        return Ok(());
    }
    let name = display_safe(session, false);
    if let Err(e) = press_enter() {
        let err = format!(
            "message still parked in `{name}` composer after submit; re-submit failed: {}",
            display_safe(&e, false)
        );
        crate::log::warning("send", &err);
        return Err(err);
    }
    // A repainting TUI may need a moment to clear the input line before
    // a capture can prove the re-press landed; poll briefly instead of
    // judging the first post-Enter frame.
    for _ in 0..3 {
        if !composer_holds() {
            crate::log::warning(
                "send",
                &format!("message still parked in `{name}` after the submit; pressed Enter again"),
            );
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let err = format!(
        "message still parked in `{name}` composer after re-submit; not confirmed delivered"
    );
    crate::log::warning("send", &err);
    Err(err)
}

/// The last 32 characters of a prompt, in order. That fragment sits at the
/// cursor even when the rest of a long prompt wrapped across the pane.
pub(crate) fn task_tail(payload: &str) -> String {
    payload
        .chars()
        .rev()
        .take(32)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

/// Fold a multiline prompt into one line for a harness that must not see a
/// bracketed paste. Paragraph and line breaks become single spaces.
pub(crate) fn collapse_to_one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for word in text.split_whitespace() {
        if pending_space {
            out.push(' ');
        }
        out.push_str(word);
        pending_space = true;
    }
    out
}

/// Wait until the pane stops changing, so the paste is fully applied before the
/// Enter is sent. Bounded: a harness that animates forever must not hold the
/// spawn.
pub(crate) fn wait_for_pane_quiet(tmux: &Tmux, session: &str, cap: std::time::Duration) {
    let started = std::time::Instant::now();
    let mut previous = String::new();
    while started.elapsed() < cap {
        std::thread::sleep(std::time::Duration::from_millis(150));
        let pane = tmux.capture(session, 60).unwrap_or_default();
        if !pane.is_empty() && pane == previous {
            return;
        }
        previous = pane;
    }
}

pub(crate) fn wait_for_pane_ready(tmux: &Tmux, session: &str) {
    use std::time::{Duration, Instant};
    let started = Instant::now();
    let mut first_paint: Option<Instant> = None;
    let mut previous = String::new();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let pane = tmux.capture(session, 60).unwrap_or_default();
        if !pane.trim().is_empty() && first_paint.is_none() {
            first_paint = Some(Instant::now());
        }
        if let Some(paint) = first_paint {
            let quiet = pane == previous;
            if (quiet && paint.elapsed() >= Duration::from_millis(900))
                || paint.elapsed() >= Duration::from_millis(3500)
            {
                return;
            }
        }
        if started.elapsed() >= Duration::from_secs(15) {
            // A harness that draws nothing must not block the spawn: the task
            // is typed anyway, and `mx worker capture` shows what happened.
            return;
        }
        previous = pane;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_task_tail_survives_a_long_wrapped_prompt() {
        let prompt = format!("{}FINAL-MARKER-42", "x".repeat(500));
        assert_eq!(task_tail(&prompt), prompt[prompt.len() - 32..]);
        assert_eq!(task_tail("short"), "short");
        assert!(task_tail("   ").trim().is_empty());
    }
}
