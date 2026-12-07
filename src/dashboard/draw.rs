//! The frame pipeline: resize handling, toast expiry, the compose-and-diff
//! paint, and the input wait. None of it forks or touches the filesystem.

use super::LoopState;
use crate::term::Terminal;
use crate::tui::{self, App};
use std::time::Duration;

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

/// Drop the toast once it is well past its deadline. It goes first because a
/// lingering toast keeps re-triggering the refresh path.
pub(super) fn expire_toast(app: &mut App, tick: &mut LoopState) {
    if let Some((_, until)) = app.toast.as_ref() {
        if tick.now > *until + 4 {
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
pub(super) fn wait_for_input(terminal: &Terminal, app: &App, tick: &LoopState) {
    let refresh_in = tick
        .refresh_period()
        .saturating_sub(tick.last_refresh.elapsed());
    let mut wait = refresh_in.min(Duration::from_millis(1000));
    if tick.refreshing {
        // A result may already be waiting on the channel.
        wait = wait.min(Duration::from_millis(25));
    }
    if let Some((_, until)) = app.toast.as_ref() {
        let toast_in = Duration::from_secs(until + 4).saturating_sub(Duration::from_secs(tick.now));
        wait = wait.min(toast_in);
    }
    if !wait.is_zero() {
        terminal.wait_readable(wait);
    }
}
