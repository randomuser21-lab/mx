use super::is_terminal_status;
use super::missing_harness_hint;
use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::{Tmux, PLACEHOLDER};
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
    // record that is still ours but closed (a kill that only marked it, a denied
    // approval) is the same leak in a quieter form: the harness
    // is live behind a record that says the worker is finished.
    let mut settled = None;
    let started = crate::registry::update(root, agent, |live| {
        // A quick worker may have reported its result already: that is a launch
        // that went well, whatever the status.
        if matches!(&*live.status, "killed" | "denied") {
            settled = Some(live.status.clone());
            return false;
        }
        live.launch.starting = None;
        true
    });
    let (primary, what) = match started {
        Ok(Some(started)) => {
            use crate::registry::events;
            match previous {
                // A refresh may have logged the end of the session this launch
                // replaces. The same incarnation is running again, and without
                // this event its real end would look like a repeat.
                Some(previous) if started.same_incarnation(previous) => {
                    events::record_reopened(root, &started, "exited");
                }
                // The record was replaced without an event.
                Some(_) => events::record_transition(root, &started, "", None),
                None => {}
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
    Err(match close_own_session(root, tmux, session, agent) {
        Ok(()) => primary,
        Err(rb) => combined_error(
            "launch rollback",
            what,
            &primary,
            &format!("failed: {}", display_safe(&rb, false)),
        ),
    })
}

/// Close the session of a launch whose record is gone or closed. The name of a
/// session is that of its worker, so after a `kill --forget` it may already
/// belong to a successor, whose record is written before its session exists:
/// under the lock, no record means no such session either.
fn close_own_session(
    root: &Path,
    tmux: &Tmux,
    session: &str,
    agent: &Worker,
) -> Result<(), String> {
    let _lock = crate::registry::lock(root);
    let taken = crate::registry::list(root)
        .unwrap_or_default()
        .iter()
        .any(|w| *w.session == *session && !w.same_incarnation(agent));
    if taken {
        return Ok(());
    }
    tmux.kill_session(session)
}

/// Whether the harness of a worker runs in `session`, and not just what a
/// launch that died half way left there.
pub(crate) fn harness_runs(tmux: &Tmux, session: &str) -> bool {
    tmux.panes_state().is_ok_and(|panes| {
        panes
            .iter()
            .any(|(name, pane)| name == session && !pane.dead && pane.command != PLACEHOLDER)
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
/// The log never heard of the failed launch, so this is no event either.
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
            Some(previous) => crate::registry::replace_quietly(root, agent, previous)?,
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

/// Apply the post-session touches and collect their warnings, plus the reason
/// when the task could not be typed (see [`super::Spawned::undelivered`]).
///
/// This adds the status hint, binds the return key, and — for a harness whose
/// CLI refuses a positional prompt — types `task` into the pane.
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
    task: Option<&str>,
    brief_text: &str,
    harness_name: &str,
    worker_name: &str,
) -> (Vec<String>, Option<String>) {
    let mut warnings = Vec::new();
    let mut undelivered = None;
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
    if let Some(task) = task {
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
                let name = display_safe(worker_name, false);
                let message = format!(
                    "could not type the task into `{}`: {}; worker `{name}` was kept without its task, send it with: mx worker send {name} TASK",
                    display_safe(harness_name, false),
                    display_safe(&e, false)
                );
                crate::log::error("spawn", &message);
                warnings.push(message.clone());
                undelivered = Some(message);
            }
        }
    }
    (warnings, undelivered)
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
    // exactly as the message path does. `Screen::holds` below compares
    // this sanitized form against a sanitized capture, so the retry
    // check sees the text the recipient actually got.
    let payload = crate::util::sanitize_terminal_text(&payload);
    let before = Screen::of_session(tmux, session);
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
        && stays_parked(&|| Screen::of_session(tmux, session).holds(&before, &payload))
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

/// How many lines above the bottom of the screen the end of the composer's text
/// may sit: a box border and a few footer lines.
const COMPOSER_LINES: usize = 8;

/// A horizontal border in [`squash`]ed form.
const RULE: &str = "\u{2500}";

/// The screen a payload is about to be typed into, last line first. The checks
/// after the submit compare with it: text that was already there says nothing
/// about the new message.
pub(crate) struct Screen(Vec<String>);

impl Screen {
    /// 200 lines rather than the few that matter: the capture ends with the
    /// blank rows below an inline TUI, which are dropped here.
    pub(crate) fn of_pane(tmux: &Tmux, pane_id: &str) -> Screen {
        Screen::read(tmux.capture_pane(pane_id, 200))
    }

    fn of_session(tmux: &Tmux, session: &str) -> Screen {
        Screen::read(tmux.capture(session, 200))
    }

    /// An unreadable pane is an empty screen, which proves nothing.
    fn read(capture: Result<String, String>) -> Screen {
        Screen(
            crate::util::sanitize_terminal_text(&capture.unwrap_or_default())
                .lines()
                .rev()
                .skip_while(|line| line.trim().is_empty())
                .map(squash)
                .collect(),
        )
    }

    /// Whether `payload` still sits in the composer of this screen, `before`
    /// being the one it was typed into.
    ///
    /// The end of its last line must be near the bottom, on a line that took
    /// the place of the prompt that was there before typing, with no prompt
    /// below it: once a message is submitted, its echo in the transcript has
    /// the emptied composer underneath.
    fn holds(&self, before: &Screen, payload: &str) -> bool {
        let mut lines = payload.lines().map(squash).filter(|line| !line.is_empty());
        let Some(first) = lines.next() else {
            return false;
        };
        let tail = task_tail(lines.next_back().as_ref().unwrap_or(&first));
        let start: String = first.chars().take(16).collect();
        (0..self.0.len().min(COMPOSER_LINES)).any(|at| {
            let (Some(line), Some(was)) = (self.0.get(at), before.0.get(at)) else {
                return false;
            };
            if line == was || !self.ends_with(at, &tail) {
                return false;
            }
            let below = &self.0[..at];
            // What the composer shows in front of the text, such as `>`.
            let prompt = self.0[at..]
                .iter()
                .find_map(|line| line.find(&start).map(|end| &line[..end]))
                .unwrap_or_default();
            if !prompt.is_empty() {
                // `was` may go on with a placeholder.
                was.starts_with(prompt) && !below.iter().any(|line| line.starts_with(prompt))
            } else if was.is_empty() {
                // No prompt sign: the only blank line to trust is the one
                // inside the bottom frame.
                below.last().is_some_and(|line| line == RULE)
                    && below.iter().filter(|line| *line == RULE).count() == 1
            } else {
                // The start of a long payload is off the screen, or on an
                // earlier line of it: `was` has to be a bare prompt sign.
                was != RULE && !was.contains(char::is_alphanumeric) && !below.contains(was)
            }
        })
    }

    /// Whether the text up to the end of line `at` ends with `tail`, which may
    /// have wrapped from the line above.
    fn ends_with(&self, at: usize, tail: &str) -> bool {
        let line = &self.0[at];
        line.ends_with(tail)
            || (!line.is_empty()
                && tail.ends_with(line.as_str())
                && self
                    .0
                    .get(at + 1)
                    .is_some_and(|above| format!("{above}{line}").ends_with(tail)))
    }
}

/// A line without its whitespace and box frame, so wrapping, padding and
/// borders do not matter. A horizontal border becomes [`RULE`].
fn squash(line: &str) -> String {
    let is_frame = |c: char| ('\u{2500}'..='\u{259f}').contains(&c);
    let text: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    let inner = text.trim_matches(is_frame);
    if inner.is_empty() && text.chars().any(|c| !matches!(c, '\u{2502}' | '\u{2503}')) {
        return RULE.to_string();
    }
    inner.to_string()
}

/// Whether the payload stays in the composer. A TUI needs a moment to clear
/// its input line after an Enter, so only a text that is there on every look
/// counts.
fn stays_parked(holds: &dyn Fn() -> bool) -> bool {
    for look in 0..4 {
        if look > 0 {
            std::thread::sleep(Duration::from_millis(150));
        }
        if !holds() {
            return false;
        }
    }
    true
}

/// Re-press Enter once when the message is still sitting on the pane's input
/// line, and record it: a send that only reached the composer must not be
/// reported as delivered. No retype — an extra Enter on an empty composer is
/// ignored by every harness, while a second copy of the text would be a real
/// duplicate if the check guessed wrong from a transcript echo.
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
    before: &Screen,
    payload: &str,
) -> Result<(), String> {
    confirm_submitted_inner(
        session,
        &|| Screen::of_pane(tmux, pane_id).holds(before, payload),
        &|| tmux.press_enter_to_pane(pane_id),
    )
}

fn confirm_submitted_inner(
    session: &str,
    composer_holds: &dyn Fn() -> bool,
    press_enter: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    if !stays_parked(composer_holds) {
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
    if !stays_parked(composer_holds) {
        crate::log::warning(
            "send",
            &format!("message still parked in `{name}` after the submit; pressed Enter again"),
        );
        return Ok(());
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

    fn parked(before: &str, after: &str, payload: &str) -> bool {
        let screen = |text: &str| Screen::read(Ok(text.to_string()));
        screen(after).holds(&screen(before), payload)
    }

    #[test]
    fn a_message_left_on_the_input_line_is_parked() {
        let box_of = |line: &str| format!("Done.\n\n────────\n{line}\n────────\n  ? help\n\n");
        assert!(parked(&box_of("> "), &box_of("> y"), "y"));
        assert!(parked(
            &box_of("> Try \"fix it\""),
            &box_of("> ping"),
            "ping"
        ));
        assert!(parked(&box_of("> "), &box_of("> one\n  go"), "one\ngo"));
        assert!(parked(
            &box_of("> "),
            &box_of("> look at the first\n  file"),
            "look at the first file"
        ));
        assert!(parked(&box_of(""), &box_of("go"), "go"));
        assert!(parked(
            "│ >        │\n╰──────────╯",
            "│ > ping   │\n╰──────────╯",
            "ping"
        ));
        // The same message, typed after one that was already parked.
        assert!(parked("> ping", "> pingping", "ping"));
        // The start of a long message has scrolled off.
        assert!(parked(
            "> ",
            "  and and and and and and and\n  the very end of it",
            &format!("a long one {} the very end of it", "and ".repeat(90))
        ));
    }

    #[test]
    fn a_submitted_message_or_unrelated_text_is_not_parked() {
        let screen = |above: &str| format!("Done.\n{above}\n────────\n> \n────────\n  ? help");
        assert!(!parked(&screen(""), &screen("\n> ping\n"), "ping"));
        assert!(!parked(&screen(""), &screen("> ping"), "ping"));
        assert!(!parked(&screen(""), &screen("> one\n  go"), "one\ngo"));
        assert!(!parked("────\n\n────\n12%", "go\n────\n\n────\n12%", "go"));
        // A status bar that ends with the letter, still or moving.
        assert!(!parked("> \n12s busy", "> \n12s busy", "y"));
        assert!(!parked("> \n12s busy", "> \n13s busy", "y"));
        // An unreadable screen proves nothing.
        assert!(!parked("", "> ping", "ping"));
    }
}
