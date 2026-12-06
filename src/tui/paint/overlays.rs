//! The full-screen overlays: the `?` help box, the project log and the panel
//! plugins' output. `compose` has already dimmed the rows under the box, so
//! these only stamp the box; every row they leave alone stays a full-width
//! blank.

use super::*;

/// Narrowest the panel column may get, and the widest it grows to.
const PANEL_MIN_WIDTH: usize = 24;
const PANEL_MAX_WIDTH: usize = 48;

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
            hint.push(&[
                FAINT],
                "mx writes failures and warnings here as they happen.");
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

/// Columns the side panel takes from the list, 0 when there is no room for one.
///
/// The list keeps the 48 columns the layout needs, so a narrow terminal shows
/// the panels through the `p` overlay instead of squeezing the worker rows.
pub(super) fn panel_column_width(app: &App, width: usize) -> usize {
    if app.panels.is_empty() || width < 48 + PANEL_MIN_WIDTH {
        return 0;
    }
    (width / 3).clamp(PANEL_MIN_WIDTH, PANEL_MAX_WIDTH)
}

/// One row of the side panel: a panel title, one of its lines, its error, or a
/// blank separator. `finish` pads it to exactly `w` columns.
pub(super) fn panel_cell(app: &App, row: usize, w: usize) -> Line {
    let mut line = Line::new(w);
    let mut index = 0;
    for panel in &app.panels {
        if index == row {
            line.push_data(&[BOLD, ACCENT], &panel.title);
            return line;
        }
        index += 1;
        for text in &panel.lines {
            if index == row {
                line.push_data(&[FG], text);
                return line;
            }
            index += 1;
        }
        if let Some(error) = &panel.error {
            if index == row {
                line.push_data(&[RED], error);
                return line;
            }
            index += 1;
        }
        // The separator between two panels.
        if index == row {
            return line;
        }
        index += 1;
    }
    line
}

/// The panels overlay: every panel's latest output in one full-frame box.
///
/// `compose` has already dimmed the rows under the box, so this only stamps the
/// box; every row it leaves alone stays a full-width blank.
pub(super) fn draw_panels(frame: &mut Frame, app: &App, width: usize, height: usize) {
    let fw = frame.width();
    let footer_row = height - 1;
    let w = width.saturating_sub(4).clamp(20, width);
    let h = footer_row.saturating_sub(2).max(3).min(height);
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = 2;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(&[BOLD], "panels");
    set_box_row(frame.rows_mut(), y, fw, x, w, title);
    // The action row owns the last interior row, so the panels share the rest.
    let limit = y + h - 3;
    let mut row = y + 1;
    for panel in &app.panels {
        if row >= limit {
            break;
        }
        let mut line = Line::new(iw);
        line.push_data(&[BOLD, ACCENT], &panel.title);
        set_box_row(frame.rows_mut(), row, fw, x, w, line);
        row += 1;
        for text in &panel.lines {
            if row >= limit {
                break;
            }
            let mut line = Line::new(iw);
            line.push_data(&[FG], text);
            set_box_row(frame.rows_mut(), row, fw, x, w, line);
            row += 1;
        }
        if let Some(error) = &panel.error {
            if row >= limit {
                break;
            }
            let mut line = Line::new(iw);
            line.push_data(&[RED], error);
            set_box_row(frame.rows_mut(), row, fw, x, w, line);
            row += 1;
        }
        if row < limit {
            set_box_row(frame.rows_mut(), row, fw, x, w, Line::new(iw));
            row += 1;
        }
    }
    if row == y + 1 {
        let mut hint = Line::new(iw);
        hint.push(&[MUTED], "no panel plugin is enabled");
        set_box_row(frame.rows_mut(), row, fw, x, w, hint);
    }
    if h >= 5 {
        let mut actions = Line::new(iw);
        actions.push(&[FAINT], "p");
        actions.push(&[MUTED], " or ");
        actions.push(&[FAINT], "esc");
        actions.push(&[MUTED], " close");
        set_box_row(frame.rows_mut(), y + h - 3, fw, x, w, actions);
    }
}

/// The `?` overlay: every browse key in one box, dismissible with `?`, `esc`
/// or `q` — never quitting. The box is clamped to the frame so a short
/// terminal still shows the top of the list rather than indexing past it.
pub(super) fn draw_help(frame: &mut Frame, width: usize, height: usize) {
    // (key, meaning) pairs; keys come straight from `handle_key`'s Browse arm.
    // Order matters: a small box clips the tail, so the keys a new reader needs
    // first (move, scroll, filter, help) come before the destructive ones.
    let rows: [(&str, &str); 15] = [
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
        ("p", "panels"),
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