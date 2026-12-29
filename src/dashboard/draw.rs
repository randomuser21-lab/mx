//! The frame pipeline: resize handling, toast expiry, the compose-and-diff
//! paint, and the input wait. None of it forks or touches the filesystem.

use super::LoopState;
use crate::term::Terminal;
use crate::tui::{self, App};
use std::time::{Duration, SystemTime};

/// Poll the window size and repaint from scratch when it moved. A frame
/// composed for the old geometry says nothing about the cells the terminal
/// still shows, so the cache is dropped and the screen cleared.
pub(super) fn resize(
    terminal: &mut Terminal,
    app: &mut App,
    tick: &mut LoopState,
) -> Result<(), String> {
    // The window size is an ioctl, not a fork: safe to poll every tick.
    let size = terminal.size();
    if size == tick.size {
        return Ok(());
    }
    tick.size = size;
    app.size = size;
    terminal
        .clear_screen()
        .map_err(|e| format!("cannot clear: {e}"))?;
    tick.painted = None;
    tick.dirty = true;
    Ok(())
}

/// How long a toast stays up, in seconds (its stamp is whole seconds, see
/// `toast_deadline`).
const TOAST_TTL_SECS: u64 = 4;

/// The wall-clock deadline of a toast stamped at `stamp` whole seconds:
/// exactly that many seconds past the Unix epoch. Reconstructing it as a
/// `SystemTime` instant is what gives the expiry and the wait below
/// sub-second resolution from a whole-seconds stamp, and keeps the two
/// computations reading the SAME deadline. A monotonic `Instant` stamped
/// when the toast is set would be finer still, but `App.toast` stores
/// `(String, u64)` and every setter lives in `actions.rs`/`tui` — outside
/// this change's perimeter — so the deadline is reconstructed here from
/// the stamp instead (the stamp's set time was within the stamped second,
/// so a toast lives between three and four seconds by this clock).
fn toast_deadline(stamp: u64) -> Option<SystemTime> {
    std::time::UNIX_EPOCH.checked_add(Duration::from_secs(stamp.saturating_add(TOAST_TTL_SECS)))
}

/// Whether a toast stamped at `stamp` is due at `now_secs` (whole seconds)
/// or at wall time `wall_now`. Both comparisons are `>=` the same deadline
/// (DB-04): at equality the toast is expired, so the wait computation can
/// never observe a live toast whose remaining time is exactly zero and
/// skip its poll — the old `>` here vs. a saturating subtraction in the
/// wait left that one-second equality window spinning with no poll.
fn toast_expired(stamp: u64, now_secs: u64, wall_now: SystemTime) -> bool {
    if now_secs >= stamp.saturating_add(TOAST_TTL_SECS) {
        return true;
    }
    toast_deadline(stamp).is_some_and(|deadline| wall_now >= deadline)
}

/// Wall-clock time left before a toast stamped at `stamp` expires,
/// sub-second precise: zero once `wall_now` reaches the deadline.
fn toast_remaining(stamp: u64, wall_now: SystemTime) -> Duration {
    toast_deadline(stamp)
        .and_then(|deadline| deadline.duration_since(wall_now).ok())
        .unwrap_or(Duration::ZERO)
}

/// The shortest wait the loop is ever willing to poll with. A computed
/// zero (a deadline crossed between the expiry check and the wait) must
/// still poll briefly instead of busy-spinning one tick at full speed;
/// the next tick's expiry check removes the cause.
const MIN_WAIT: Duration = Duration::from_millis(1);

pub(super) fn clamp_wait(wait: Duration) -> Duration {
    if wait.is_zero() {
        MIN_WAIT
    } else {
        wait
    }
}

/// Drop the toast once it reaches its deadline. It goes first because a
/// lingering toast keeps re-triggering the refresh path.
pub(super) fn expire_toast(app: &mut App, tick: &mut LoopState) {
    if let Some((_, stamp)) = app.toast.as_ref() {
        let stamp = *stamp;
        if toast_expired(stamp, tick.now, SystemTime::now()) {
            app.toast = None;
            tick.dirty = true;
        }
    }
}

/// Compose and paint a frame, diffing against the cached one. An overlay
/// changes what the whole screen means, so a screen change clears and forgets
/// the cache instead of diffing.
pub(super) fn draw(terminal: &mut Terminal, app: &App, tick: &mut LoopState) -> Result<(), String> {
    let size = tick.size;
    let screen = tui::screen_id(app);
    // `tmux attach` leaves through `suspend` and comes back through `resume`,
    // which re-enters the alternate screen and wipes it. The cached frame
    // still describes the wiped pixels, so diffing against it would repaint
    // only the few rows that changed while we were away. Drop it: a cleared
    // screen needs a complete frame.
    let screen_reset = terminal.take_screen_reset();
    let screen_changed = screen != tick.last_screen;
    if screen_changed || screen_reset {
        tick.last_screen = screen;
        if screen_changed {
            terminal
                .clear_screen()
                .map_err(|e| format!("cannot clear: {e}"))?;
        }
        tick.painted = None;
    }
    // Two frames alternate: this one is the spare the last repaint handed
    // back, so every row comes back with the allocation it grew to instead of
    // a fresh `String` per row. On a dashboard following a streaming worker
    // that is the dominant allocator cost of a frame.
    let mut frame = tick
        .spare
        .take()
        .unwrap_or_else(|| tui::Frame::new(size.0, size.1));
    tui::compose_into(app, size.0, size.1, &mut frame);
    let out = &mut tick.out;
    out.clear();
    tui::paint(&frame, tick.painted.as_ref(), out);
    if !out.is_empty() {
        if tick.no_color {
            tui::strip_colors(out);
        }
        terminal
            .draw(out)
            .map_err(|e| format!("cannot draw: {e}"))?;
    }
    // The frame just painted becomes the comparison for the next one; the frame
    // it replaced becomes the spare to compose into.
    tick.spare = tick.painted.replace(frame);
    tick.dirty = false;
    Ok(())
}

/// Block until the terminal has input or the next refresh is due, instead of
/// spinning a fixed poll window. The timeout only caps how long a window
/// resize can go unnoticed, and `poll` costs nothing while it waits, so the cap
/// is a second rather than a quarter of one: four wake-ups a second bought a
/// resize that lands instantly instead of within a second, and the loop pays for
/// them on every idle tick.
///
/// TUI-04: on Linux that 1 s cap is now only the safety net, not the
/// resize latency. `Terminal::wait_readable` polls the `SIGWINCH`
/// self-pipe beside the tty, so a resize wakes this wait at once (a
/// signal landing while drawing latches the pending flag the wait
/// checks first). Off Linux there is no self-pipe and the cap is the
/// documented worst case, as it was before.
pub(super) fn wait_for_input(
    terminal: &Terminal,
    app: &App,
    tick: &LoopState,
    esc_remaining: Option<Duration>,
) {
    terminal.wait_readable(clamp_wait(next_wait(app, tick, esc_remaining)));
}

/// The wait before the next tick, given the state the loop carries and how
/// long the key parser may still hold a lone `ESC`. Pure so the arithmetic can
/// be tested without a `Terminal`.
pub(super) fn next_wait(app: &App, tick: &LoopState, esc_remaining: Option<Duration>) -> Duration {
    let refresh_in = tick
        .refresh_period()
        .saturating_sub(tick.last_refresh.elapsed());
    let mut wait = refresh_in.min(Duration::from_millis(1000));
    if tick.refreshing {
        // A result may already be waiting on the channel.
        wait = wait.min(Duration::from_millis(25));
    }
    if let Some((_, stamp)) = app.toast.as_ref() {
        // Sub-second remaining time to the same deadline `expire_toast`
        // checks, so the loop wakes at the deadline instead of polling
        // straight through it (DB-04).
        wait = wait.min(toast_remaining(*stamp, SystemTime::now()));
    }
    if let Some(remaining) = esc_remaining {
        // The parser only resolves a held lone `ESC` when the loop calls
        // `flush_expired`, so that deadline is a wake-up like the toast's:
        // without it `Esc` waits out the refresh cap instead of
        // `ESC_TIMEOUT`.
        wait = wait.min(remaining);
    }
    wait
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall(secs: u64) -> SystemTime {
        std::time::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn toast_expires_at_equality_not_after_it() {
        // DB-04: stamped at 100 with a 4 s TTL, the deadline second itself
        // (104) is already expired — the same `>=` the wait side assumed.
        assert!(!toast_expired(100, 103, wall(103)));
        assert!(toast_expired(100, 104, wall(104)), "equality expires");
        assert!(toast_expired(100, 105, wall(105)));
    }

    #[test]
    fn toast_expiry_is_subsecond_precise() {
        // Within the deadline second, the wall clock decides: just before
        // the deadline instant the toast lives, at it it is gone.
        let just_before = wall(104) - Duration::from_millis(1);
        assert!(!toast_expired(100, 103, just_before));
        let remaining = toast_remaining(100, just_before);
        assert_eq!(remaining, Duration::from_millis(1));
        assert_eq!(toast_remaining(100, wall(104)), Duration::ZERO);
        assert_eq!(
            toast_remaining(100, wall(102) + Duration::from_millis(500)),
            Duration::from_millis(1500),
            "remaining keeps the fractional part the seconds stamp dropped"
        );
    }

    #[test]
    fn clamped_wait_never_polls_with_zero() {
        assert_eq!(clamp_wait(Duration::ZERO), MIN_WAIT);
        assert!(clamp_wait(Duration::ZERO) > Duration::ZERO);
        assert_eq!(
            clamp_wait(Duration::from_millis(25)),
            Duration::from_millis(25)
        );
    }

    /// An `App` built by hand: the `tui` test helper is private to that
    /// module.
    fn test_app() -> App {
        App {
            root: std::path::PathBuf::from("/tmp/project"),
            cfg: crate::config::Config::default(),
            workers: Vec::new(),
            selected: 0,
            screen: crate::tui::Screen::Browse,
            toast: None,
            orchestrator: String::new(),
            quit: false,
            size: (100, 30),
            filter: crate::tui::Field::new(""),
            filtering: false,
            log: Vec::new(),
            log_scroll: 0,
            feed: std::collections::HashMap::new(),
            seen: std::collections::HashMap::new(),
            results: std::collections::HashMap::new(),
            input: false,
            tree: crate::tui::TreeIndex::default(),
            objective_count: 0,
        }
    }

    #[test]
    fn expire_toast_clears_at_deadline_equality() {
        let mut app = test_app();
        app.toast = Some(("saved".to_string(), 100));
        let mut tick = LoopState::new(104);
        expire_toast(&mut app, &mut tick);
        assert!(
            app.toast.is_none(),
            "deadline equality must expire in the loop too"
        );
        assert!(tick.dirty);
    }

    #[test]
    fn next_wait_keeps_the_refresh_cap_without_an_esc_deadline() {
        let app = test_app();
        let mut tick = LoopState::new(100);
        // A tick whose refresh is due now: the 1 s cap is the whole wait.
        tick.last_refresh = std::time::Instant::now();
        assert_eq!(next_wait(&app, &tick, None), Duration::from_millis(1000));
    }

    #[test]
    fn next_wait_honours_the_esc_deadline() {
        let app = test_app();
        let mut tick = LoopState::new(100);
        tick.last_refresh = std::time::Instant::now();
        // A held lone ESC caps the wait at the parser's deadline instead
        // of the 1 s refresh cap.
        let wait = next_wait(&app, &tick, Some(Duration::from_millis(50)));
        assert!(
            wait <= Duration::from_millis(50),
            "{wait:?} exceeded the ESC deadline"
        );
        // An already-expired deadline is clamped to a poll, never a spin.
        let expired = next_wait(&app, &tick, Some(Duration::ZERO));
        assert!(expired.is_zero());
        assert!(clamp_wait(expired) > Duration::ZERO);
    }
}
