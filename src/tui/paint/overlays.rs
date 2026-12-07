//! The full-screen overlays: the `?` help box and the project log. `compose`
//! has already dimmed the rows under the box, so these only stamp the box;
//! every row they leave alone stays a full-width blank.

use super::{LOG_LINES, Frame, App, draw_box, Line, BOLD, display_width, FAINT, set_box_row, MUTED, FG, ACCENT};

/// `lines 25-48 of 120`, or empty when the whole log already fits.
fn log_note(available: usize, scroll: usize, len: usize) -> String {
    if available == 0 || len <= available {
        return String::new();
    }
    let start = len.saturating_sub(available.saturating_add(scroll));
    let end = (start + available).min(len);
    format!(
        "last {} lines  ·  {}-{} of {}",
        LOG_LINES,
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
/// or `q` — never quitting. The box is clamped to the frame so a short
/// terminal still shows the top of the list rather than indexing past it.
pub(super) fn draw_help(frame: &mut Frame, width: usize, height: usize) {
    // (key, meaning) pairs; keys come straight from `handle_key`'s Browse arm.
    // Order matters: a small box clips the tail, so the keys a new reader needs
    // first (move, scroll, filter, help) come before the destructive ones.
    let rows: [(&str, &str); 14] = [
        ("j / k, up / down", "move the selection"),
        ("g / G", "jump to the top / bottom of the list"),
        ("enter", "attach to the selected session"),
        ("i", "type into the session (esc stops)"),
        ("/", "filter the list"),
        ("?", "this help"),
        ("L", "open the project log"),
        ("n", "new worker"),
        ("r", "restart the selected worker"),
        ("d", "mark done"),
        ("P", "pause the selected worker"),
        ("x", "close the session (history stays)"),
        ("X, delete", "delete the record permanently"),
        ("q", "quit the dashboard"),
    ];
    let fw = frame.width();
    let w = 62.min(width.saturating_sub(4)).max(30);
    let h = (rows.len() + 5).min(height);
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(&[BOLD], "keys");
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    for (offset, (key, meaning)) in rows.iter().enumerate() {
        if y + 2 + offset >= y + h - 3 {
            break;
        }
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
    if h >= 5 {
        set_box_row(frame.rows_mut(), y + h - 3, fw, x, w, actions);
    }
}
