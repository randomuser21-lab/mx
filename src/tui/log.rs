//! The log overlay's text window: how much is loaded, how far it can scroll,
//! and the scroll keys' state changes. The box itself is drawn in `paint`.

use super::{App, Screen};

/// Lines the log overlay loads. `log::read_tail` runs once when the overlay
/// opens, so this is a read budget for that one call, never a per-frame one.
pub(crate) const LOG_LINES: usize = 200;

/// Rows of log text the overlay shows at once. `draw_log` sizes its box from
/// the same numbers, so a scroll key and the painter agree on the window. The
/// box keeps one row for its action line, hence the five.
pub(crate) fn log_window(app: &App) -> usize {
    let (width, height) = app.size;
    if width < 48 || height < 12 {
        return 1;
    }
    let box_h = height.saturating_sub(4).max(6);
    box_h.saturating_sub(5).max(1)
}

/// Furthest the log view can be parked from the tail.
pub(crate) fn max_log_scroll(app: &App) -> usize {
    app.log.len().saturating_sub(log_window(app))
}

/// True when the log is longer than the box, i.e. scrolling does something.
pub(crate) fn log_scrollable(app: &App) -> bool {
    max_log_scroll(app) > 0
}

/// Scroll the log by whole pages. Positive pages walk into the past.
pub(crate) fn scroll_log(app: &mut App, pages: i32) {
    let page = log_window(app).max(1);
    let step = page.saturating_mul(pages.unsigned_abs() as usize);
    let max = max_log_scroll(app);
    let current = app.log_scroll.min(max);
    app.log_scroll = if pages >= 0 {
        current.saturating_add(step).min(max)
    } else {
        current.saturating_sub(step)
    };
}

/// Park the log on its oldest loaded line.
pub(crate) fn scroll_log_start(app: &mut App) {
    app.log_scroll = max_log_scroll(app);
}

/// Return the log to its tail: the newest line sits on the bottom row.
pub(crate) fn scroll_log_end(app: &mut App) {
    app.log_scroll = 0;
}

/// Dismiss the log overlay and drop the text read on open. Every dismissal
/// path — the normal keys and the tiny-screen escape hatch — goes through
/// here, so a closed overlay never keeps stale lines or a stale scroll.
pub(crate) fn close_log(app: &mut App) {
    app.screen = Screen::Browse;
    app.log.clear();
    app.log_scroll = 0;
}
