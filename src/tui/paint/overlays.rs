//! The full-screen overlays: the `?` help box and the project log. `compose`
//! has already dimmed the rows under the box, so these only stamp the box;
//! every row they leave alone stays a full-width blank.

use super::{
    display_width, draw_box, help_window, set_box_row, App, Frame, Line, ACCENT, BOLD, FAINT, FG,
    HELP_ROWS, MUTED,
};

/// `lines 25-48 of 120`, or empty when the whole log already fits.
fn log_note(available: usize, scroll: usize, len: usize) -> String {
    if available == 0 || len <= available {
        return String::new();
    }
    let start = len.saturating_sub(available.saturating_add(scroll));
    let end = (start + available).min(len);
    // Count the rows this box actually draws, not `LOG_LINES`: that is the
    // read budget for one `read_tail` call, so on a short file it would claim
    // lines that were never loaded and contradict the window readout.
    format!(
        "last {} lines  ·  {}-{} of {}",
        end.saturating_sub(start).max(1),
        start + 1,
        end.max(start + 1),
        len
    )
}

/// The project log, read once when `L` was pressed. The box is a window on
/// text that is already in `App.log`: nothing here touches the file.
pub(super) fn draw_log(frame: &mut Frame, app: &App, width: usize, height: usize) {
    let fw = frame.width();
    let w = width.saturating_sub(8).clamp(30, width);
    let h = height.saturating_sub(4).max(6).min(height);
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let available = h.saturating_sub(5).max(1);
    let scroll = app.log_scroll.min(app.log.len().saturating_sub(available));

    let mut title = Line::new(iw);
    title.push(&[BOLD], "mx.log");
    let note = log_note(available, scroll, app.log.len());
    if !note.is_empty() {
        let room = iw.saturating_sub(title.used + display_width(&note) + 1);
        title.spaces(room);
        title.push(&[FAINT], &note);
    }
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);

    if app.log.is_empty() {
        let mut hint = Line::new(iw);
        hint.push(&[MUTED], "Nothing logged yet.");
        set_box_row(frame.rows_mut(), y + 2, fw, x, w, hint);
        // The action row owns the last interior row, so the second hint only
        // fits while the box is taller than its minimum.
        if h > 6 {
            let mut hint = Line::new(iw);
            hint.push(
                &[FAINT],
                "mx writes failures and warnings here as they happen.",
            );
            set_box_row(frame.rows_mut(), y + 3, fw, x, w, hint);
        }
    } else {
        let len = app.log.len();
        let start = len.saturating_sub(available.saturating_add(scroll));
        let end = (start + available).min(len);
        for (offset, text) in app.log[start..end].iter().enumerate() {
            let mut line = Line::new(iw);
            // Log lines are already sanitized when they were loaded; pushing
            // through `push_data` keeps that true if a line ever arrives from
            // a path that forgot.
            line.push_data(&[FG], text);
            set_box_row(frame.rows_mut(), y + 2 + offset, fw, x, w, line);
        }
    }

    let mut actions = Line::new(iw);
    actions.push(&[FAINT], "L");
    actions.push(&[MUTED], " or ");
    actions.push(&[FAINT], "esc");
    actions.push(&[MUTED], " close   ");
    actions.push(&[FAINT], "pgup/pgdn");
    actions.push(&[MUTED], " scroll");
    set_box_row(frame.rows_mut(), y + h - 3, fw, x, w, actions);
}

/// The `?` overlay: every browse key in one box, dismissible with `?`, `esc`
/// or `q` — never quitting.
///
/// The table is taller than a small terminal, so the box is a *window* on it:
/// `scroll` is the first table row drawn, and the action row says so whenever
/// there is more to see. The box never grows past the frame and every row
/// stays inside it, but no key is ever out of reach — `pgup`/`pgdn`, `home`
/// and `end` walk the rest.
pub(super) fn draw_help(frame: &mut Frame, width: usize, height: usize, scroll: usize) {
    let rows = &HELP_ROWS;
    let fw = frame.width();
    let w = 62.min(width.saturating_sub(4)).max(30);
    let h = (rows.len() + 5).min(height);
    // One window for the painter and the keys (`help_window`), so a `pgdn`
    // moves exactly what this loop draws and never overshoots.
    let window = help_window(height);
    let max = rows.len().saturating_sub(window);
    let scroll = scroll.min(max);
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(&[BOLD], "keys");
    if max > 0 {
        // Which rows of the table are on screen, the way `log_note` says it
        // for the log: without it a clipped list looks like the whole list.
        let note = format!(
            "{}-{} of {}",
            scroll + 1,
            (scroll + window).min(rows.len()),
            rows.len()
        );
        let room = iw.saturating_sub(title.used + display_width(&note) + 1);
        title.spaces(room);
        title.push(&[FAINT], &note);
    }
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    // Only the visible window is stamped: the rows below it belong to the
    // scroll, not to the painter, so nothing is drawn outside the box.
    for (offset, (key, meaning)) in rows[scroll..(scroll + window).min(rows.len())]
        .iter()
        .enumerate()
    {
        let mut line = Line::new(iw);
        line.push(&[ACCENT], key);
        line.push(&[MUTED], "  ");
        line.push(&[FG], meaning);
        set_box_row(frame.rows_mut(), y + 2 + offset, fw, x, w, line);
    }
    let mut actions = Line::new(iw);
    actions.push(&[FAINT], "?");
    actions.push(&[MUTED], " close   ");
    actions.push(&[FAINT], "esc");
    actions.push(&[MUTED], " close");
    if max > 0 {
        actions.push(&[MUTED], "   ");
        actions.push(&[FAINT], "pgup/pgdn");
        actions.push(&[MUTED], " scroll");
    }
    if h >= 5 {
        set_box_row(frame.rows_mut(), y + h - 3, fw, x, w, actions);
    }
}
