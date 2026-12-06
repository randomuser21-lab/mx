use super::*;
use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;
use std::time::Duration;

/// Create the session for a record that is already saved.
///
/// The caller must have written the record and released the registry lock: the
/// launch below starts the harness process and can block for seconds, and the
/// flock must not cover it. A launch that fails leaves no record, no session
/// and nothing left behind.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_session(
    root: &Path,
    cfg: &Config,
    tmux: &dyn crate::backend::Backend,
    harness: &crate::config::Harness,
    session: &str,
    dir: &Path,
    command: &str,
    envs: &[(String, String)],
    agent: &Worker,
) -> Result<(), String> {
    if let Err(e) = tmux.new_session(session, dir.to_str().unwrap_or(""), command, envs) {
        let _ = crate::registry::remove(root, &agent.name);
        // A pane shell reports a missing binary as "command not found: claude",
        // which names neither the harness nor what is installed. Turn that one
        // case into the mx-level error `mx doctor` already knows how to state.
        let available: Vec<String> = cfg.enabled_harnesses().map(|h| h.name.clone()).collect();
        let detail = missing_harness_hint(&e, harness, &available)
            .unwrap_or_else(|| format!("cannot create tmux session: {}", display_safe(&e, false)));
        return Err(detail);
    }
    // The record was written before the lock was released, so a concurrent
    // `kill` may have removed it while the session was starting. A session no
    // record tracks is worse than a failed spawn: close it and say so.
    match crate::registry::find(root, &agent.name) {
        // A registry read error says nothing about the record: keep the session.
        Err(_) => {}
        Ok(Some(current))
            if current.created == agent.created && current.session == agent.session => {}
        Ok(_) => {
            let _ = tmux.kill_session(session);
            return Err(format!(
                "worker `{}` was removed while it was starting",
                display_safe(&agent.name, false)
            ));
        }
    }
    Ok(())
}

/// Apply the post-session touches and collect their warnings.
///
/// This adds the status hint, binds the return key, and — for a harness whose
/// CLI refuses a positional prompt — types the task into the pane. The task is
/// skipped on a resume: the saved conversation already contains the original
/// task, and typing it again would duplicate it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn post_session_warnings(
    cfg: &Config,
    tmux: &Tmux,
    session: &str,
    orchestrator: &str,
    kind: crate::harness::HarnessKind,
    task: &str,
    resume: bool,
    fresh: bool,
    brief_text: &str,
    harness_name: &str,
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
            format!("  mx | return: {}", orchestrator)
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
    let extended_keys = kind == crate::harness::HarnessKind::Freepi;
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
        && (!(resume && !fresh) || kind.retypes_task_on_resume())
    {
        let text = if brief_text.trim().is_empty() {
            task.to_string()
        } else {
            format!("{}\n\nYour first task:\n{}", brief_text.trim_end(), task)
        };
        match deliver_task_by_keys(tmux, session, &text, kind) {
            Ok(mut notes) => warnings.append(&mut notes),
            Err(e) => warnings.push(format!(
                "could not type the task into `{}`: {}",
                display_safe(harness_name, false),
                display_safe(&e, false)
            )),
        }
    }
    warnings
}

/// Record a freshly discovered Prime session identity into the live record.
///
/// Prime discovery polls the daemon for up to ten seconds, so the caller must
/// have released the registry flock before calling this. Returns `Ok(Some)`
/// when the spawn should return early with the (possibly updated) record, and
/// `Ok(None)` to fall through with any warnings appended.
pub(crate) fn record_prime_identity(
    root: &Path,
    harness: &crate::config::Harness,
    agent: &Worker,
    is_prime: bool,
    warnings: &mut Vec<String>,
) -> Result<Option<Spawned>, String> {
    if !is_prime || agent.prime_session_id.is_some() {
        return Ok(None);
    }
    let (identity, warning) = discover_prime_identity(root, harness, agent);
    if let Some(warning) = warning {
        warnings.push(warning);
    }
    let (session_file, session_id) = match identity {
        Some(identity) => identity,
        None => return Ok(None),
    };
    let mut updated = agent.clone();
    updated.prime_session_file = Some(session_file.into());
    updated.prime_session_id = Some(session_id.into());
    // The lock was released for discovery, so a concurrent kill may have
    // removed the record. Merge into the live record instead of resurrecting
    // it, and never assign this spawn's identity to a different incarnation
    // that reused the name.
    let _lock = crate::registry::lock(root)?;
    match crate::registry::find(root, &updated.name)? {
        Some(mut current)
            if current.created == updated.created
                && current.session == updated.session
                && !is_terminal_status(&current.status) =>
        {
            if current.prime_session_id.is_some() {
                return Ok(Some(Spawned {
                    agent: current,
                    warnings: std::mem::take(warnings),
                }));
            }
            current.prime_session_file = updated.prime_session_file;
            current.prime_session_id = updated.prime_session_id;
            match crate::registry::save(root, &current) {
                Ok(()) => {
                    return Ok(Some(Spawned {
                        agent: current,
                        warnings: std::mem::take(warnings),
                    }))
                }
                Err(e) => warnings.push(format!(
                    "could not persist Prime session identity for `{}`: {}",
                    display_safe(&current.name, false),
                    display_safe(&e, false)
                )),
            }
        }
        Some(_) => warnings.push(format!(
            "`{}` was replaced before its Prime identity could be recorded",
            display_safe(&updated.name, false)
        )),
        None => warnings.push(format!(
            "`{}` was removed before its Prime identity could be recorded",
            display_safe(&updated.name, false)
        )),
    }
    Ok(None)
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
pub(crate) fn deliver_task_by_keys(
    tmux: &Tmux,
    session: &str,
    text: &str,
    kind: crate::harness::HarnessKind,
) -> Result<Vec<String>, String> {
    wait_for_pane_ready(tmux, session);
    // free-pi's `extended-keys` is set by `configure_session` at launch (it is
    // best-effort and only needs to be on before the TUI paints), so it is not
    // a separate fork here.
    // Newlines travel as one bracketed paste. That is the readable form, but a
    // harness that cannot finish a paste would never see the Enter.
    let payload = if kind.multiline_keys() {
        text.to_string()
    } else {
        collapse_to_one_line(text)
    };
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
    // reports a successful spawn and `wait_workers` never resolves. Recover
    // the way an operator would - retype and submit once - but only when the
    // text is still visible on the input line.
    if kind == crate::harness::HarnessKind::Freepi && composer_holds(tmux, session, &payload) {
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
pub(crate) fn composer_holds(
    tmux: &dyn crate::backend::Backend,
    session: &str,
    payload: &str,
) -> bool {
    let tail = task_tail(payload);
    if tail.trim().is_empty() {
        return false;
    }
    let Ok(capture) = tmux.capture(session, 12) else {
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
/// duplicate if `composer_holds` guessed wrong from a transcript echo.
pub(crate) fn confirm_submitted(tmux: &dyn crate::backend::Backend, session: &str, payload: &str) {
    if !composer_holds(tmux, session, payload) {
        return;
    }
    let name = display_safe(session, false);
    if let Err(e) = tmux.press_enter(session) {
        crate::log::warning("send", &format!("{}: re-submit failed: {}", name, e));
        return;
    }
    crate::log::warning(
        "send",
        &format!(
            "message still parked in `{}` after the submit; pressed Enter again",
            name
        ),
    );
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
pub(crate) fn wait_for_pane_quiet(
    tmux: &dyn crate::backend::Backend,
    session: &str,
    cap: std::time::Duration,
) {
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

pub(crate) fn wait_for_pane_ready(tmux: &dyn crate::backend::Backend, session: &str) {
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
