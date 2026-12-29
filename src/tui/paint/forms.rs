//! The modal dialogs: the new-worker form and the three confirm boxes. Each
//! draws a `draw_box` and stamps its interior rows with [`set_box_row`].

use std::collections::VecDeque;

use super::{
    draw_box, set_box_row, set_overlay_row, wrap, App, Field, Frame, Line, NewAgentForm, ACCENT,
    BG_DIM, BOLD, FAINT, FG, FORM_MIN_SIZE, GREEN, MUTED, RED, YELLOW,
};

/// The new-worker form: a boxed set of labelled fields, a live info line and
/// an error line. Below `FORM_MIN_SIZE` it degrades to a two-line notice.
pub(super) fn draw_new_form(
    frame: &mut Frame,
    app: &App,
    form: &NewAgentForm,
    width: usize,
    height: usize,
) {
    let fw = frame.width();
    // The form has a row pair per field; below this the info line and the
    // error line would overlap the border.
    if width < FORM_MIN_SIZE.0 || height < FORM_MIN_SIZE.1 {
        let room = width.saturating_sub(4);
        let mut line = Line::new(room);
        line.push(
            &[BG_DIM, YELLOW],
            &format!(
                "terminal too small for the new-worker form (need {}x{})",
                FORM_MIN_SIZE.0, FORM_MIN_SIZE.1
            ),
        );
        set_overlay_row(frame.rows_mut(), height / 2 - 1, fw, 3, room, line, BG_DIM);
        let mut hint = Line::new(room);
        hint.push(&[BG_DIM, FAINT], "esc cancel");
        set_overlay_row(
            frame.rows_mut(),
            (height / 2 + 2).min(height) - 1,
            fw,
            3,
            room,
            hint,
            BG_DIM,
        );
        return;
    }
    let w = 78.min(width.saturating_sub(4)).max(50);
    let h = 19;
    let y = (height.saturating_sub(h)) / 2 + 1;
    let x = (width.saturating_sub(w)) / 2 + 1;
    // The interior is narrower than the box: a border, a space, the text,
    // a space, a border.
    let inner = w.saturating_sub(4);
    draw_box(frame.rows_mut(), fw, x, y, w, h);

    // Every row is composed in one go, borders included: composing a row
    // twice would erase the first pass.
    let stamp = |frame: &mut Frame, row: usize, line: Line| {
        set_box_row(frame.rows_mut(), row, fw, x, w, line);
    };

    let Some(harness) = form
        .harnesses
        .get(form.harness_idx)
        .and_then(|name| app.cfg.harness(name))
    else {
        let mut line = Line::new(inner);
        line.push(&[RED], "No harness is configured.");
        stamp(frame, y, line);
        let mut hint = Line::new(inner);
        hint.push(&[FAINT], "esc close   see `mx config` for the file");
        stamp(frame, y + h - 3, hint);
        return;
    };

    let mut header = Line::new(inner);
    header.push(&[ACCENT], "+");
    header.push(&[BOLD], " new worker");
    header.push(&[MUTED], "   isolated harness session");
    stamp(frame, y, header);

    let labels = ["name", "harness", "model", "task"];
    for (idx, label) in labels.iter().enumerate() {
        let fy = y + 3 + idx * 2;
        let focused = form.focus == idx;
        let mut row = Line::new(inner);
        row.push(&[if focused { ACCENT } else { MUTED }], label);
        row.spaces(10usize.saturating_sub(label.chars().count()));
        let field = inner.saturating_sub(10);
        match idx {
            0 => row.append(&field_line(&form.name, field, focused, "reviewer")),
            1 => {
                let mut value = Line::new(field);
                value.push_data(&[FG], &harness.label);
                value.push_data(&[FAINT], &format!("  ({})", harness.command));
                row.append(&value);
            }
            2 => {
                let placeholder = if harness.model_args.is_empty() {
                    "harness default (no model_args)"
                } else {
                    "harness default"
                };
                row.append(&field_line(&form.model, field, focused, placeholder));
            }
            _ => row.append(&field_line(
                &form.task,
                field,
                focused,
                "what should it work on?",
            )),
        }
        stamp(frame, fy, row);

        // The harness row takes a second line for its arrows, so the marker
        // sits under the value and nothing shifts sideways.
        let arrows = match idx {
            1 if focused => Some(ACCENT),
            _ => None,
        };
        if let Some(color) = arrows {
            let mut line = Line::new(inner);
            line.spaces(10 + field.saturating_sub(2));
            line.push(&[color], "◀▶");
            stamp(frame, fy + 1, line);
        }
    }

    let info = match form.focus {
        1 => format!("harnesses: {}", form.harnesses.join(" / ")),
        2 if harness.model_args.is_empty() => {
            "this harness takes no model on its command line (no model_args)".to_string()
        }
        2 if harness.models.is_empty() => {
            "model: harness default · configure models = [...] to list choices".to_string()
        }
        2 => format!("models: {}", harness.models.join(" / ")),
        _ => format!(
            "starts {} in a new tmux session · leave task empty to open it interactively",
            harness.label
        ),
    };
    for (offset, part) in wrap(&info, inner).into_iter().take(2).enumerate() {
        let mut line = Line::new(inner);
        line.push(&[FAINT], &part);
        stamp(frame, y + 13 + offset, line);
    }

    if let Some(err) = &form.error {
        let mut line = Line::new(inner);
        line.push(&[RED], err);
        stamp(frame, y + 15, line);
    }

    let mut actions = Line::new(inner);
    actions.push(
        &[FAINT],
        if form.focus == 3 {
            "tab next   shift-tab back   enter new line   ctrl-s create   esc cancel"
        } else {
            "tab next   shift-tab back   enter create   esc cancel"
        },
    );
    stamp(frame, y + h - 3, actions);
}

/// One input field, scrolled by **rendered clusters** so a wide or multi-code
/// point glyph never pushes the cursor off the field and is never cut in half.
///
/// The columns counted here come from [`crate::util::display_width`], the same
/// cluster walk `Line::push` uses to clip, so the window never measures text one
/// way and draws it another.
pub(super) fn field_line(field: &Field, width: usize, focused: bool, placeholder: &str) -> Line {
    let mut line = Line::new(width);
    let text = field.text.as_str();
    if text.is_empty() && !focused {
        line.push(&[FAINT], placeholder);
        return line;
    }
    // One column of the row is reserved for the cursor block itself.
    let budget = width.saturating_sub(1);
    // The visible window is a run of whole clusters ending at the cursor. Its
    // clusters are queued as `(byte offset, columns)` and dropped from the front
    // once the run overruns the budget: the text is walked once, no cluster is
    // measured twice, and the queue never holds more than the columns that fit.
    let mut window: VecDeque<(usize, usize)> = VecDeque::new();
    let mut window_w = 0usize;
    // The cursor is snapped **forward** to a cluster boundary: a cursor lodged
    // between `e` and its combining accent, or inside a ZWJ sequence, draws
    // after the whole cluster, so a base never parts from its marks.
    let mut cursor_at = text.len();
    let mut off = 0usize;
    let mut seen = 0usize;
    while off < text.len() {
        // On a cluster boundary: the window is everything before it.
        if field.cursor <= seen {
            cursor_at = off;
            break;
        }
        let clen = crate::util::cluster_len(&text[off..]);
        let cluster = &text[off..off + clen];
        let w = crate::util::display_width(cluster);
        window.push_back((off, w));
        window_w += w;
        while window_w > budget {
            match window.pop_front() {
                Some((_, dropped)) => window_w -= dropped,
                None => break,
            }
        }
        let chars = cluster.chars().count();
        if field.cursor < seen + chars {
            // Inside this cluster: the cursor draws after it, marks included.
            cursor_at = off + clen;
            break;
        }
        off += clen;
        seen += chars;
    }
    // The block under the cursor: one cluster, widened over any following
    // zero-width cluster so it always covers a column, and at the end of the
    // text a blank cell instead.
    let mut cur_end = cursor_at;
    let mut cur_w = 0usize;
    while cur_end < text.len() && cur_w == 0 {
        let clen = crate::util::cluster_len(&text[cur_end..]);
        cur_w += crate::util::display_width(&text[cur_end..cur_end + clen]);
        cur_end += clen;
    }
    // A two-column cursor cluster needs its second column too, or `Line::push`
    // would clip the whole block away and leave the cursor invisible.
    let reserve = cur_w.max(1);
    while window_w + reserve > width {
        match window.pop_front() {
            Some((_, dropped)) => window_w -= dropped,
            None => break,
        }
    }
    let start_at = window.front().map_or(cursor_at, |&(start, _)| start);
    // The tail only has to fill what the row has left.
    let mut rest_at = cur_end;
    let mut cols = window_w + reserve;
    while rest_at < text.len() {
        let clen = crate::util::cluster_len(&text[rest_at..]);
        let w = crate::util::display_width(&text[rest_at..rest_at + clen]);
        if cols + w > width {
            break;
        }
        cols += w;
        rest_at += clen;
    }
    let before = &text[start_at..cursor_at];
    let cur = &text[cursor_at..cur_end];
    let rest = &text[cur_end..rest_at];
    if focused {
        line.push(&[FG], before);
        if cur_w == 0 {
            // A zero-width cluster cannot own the block on its own: a blank
            // cell follows it, so the block always paints one column.
            let mut block = String::with_capacity(cur.len() + 1);
            block.push_str(cur);
            block.push(' ');
            line.push(&["\x1b[7m"], &block);
        } else {
            line.push(&["\x1b[7m"], cur);
        }
        line.push(&["\x1b[27m"], rest);
    } else {
        let mut all = String::with_capacity(before.len() + cur.len() + rest.len() + 1);
        all.push_str(before);
        all.push_str(cur);
        if cur_w == 0 {
            all.push(' ');
        }
        all.push_str(rest);
        line.push(&[FG], &all);
    }
    line
}

/// The three confirm dialogs (close, restart, delete) are the same box: a
/// title, a wrapped explanation and a `y` / `esc` action row. Only the width,
/// the title's styling, the wording and the colour of the `y` key differ, so
/// they share this body and stay byte-identical to what each drew before.
struct Confirm {
    /// Upper bound on the box width, before the terminal is taken into account.
    max_width: usize,
    /// The verb in the title, trailing space included.
    title: &'static str,
    /// The verb in the action row.
    action: &'static str,
    /// Style of the title's verb and question mark. `None` draws the whole
    /// title as one bold run, which is what the close dialog does.
    verb_style: Option<&'static str>,
    body: &'static str,
    /// Whether the explanation wraps to the box width. The close dialog's
    /// line is short enough to be clipped by its row instead, as it was.
    wrap_body: bool,
    /// Colour of the `y` key: green while the action is recoverable, red when
    /// it destroys the record.
    key_style: &'static str,
    /// One more line under the body: who else the action reaches.
    also: Option<String>,
}

/// The line that says an action on `name` reaches its whole subtree, `None`
/// for a worker without descendants. Counted with the walk the kill uses, so
/// the dialog cannot promise less than it closes.
fn descendants_note(app: &App, name: &str, verb: &str) -> Option<String> {
    let below = crate::worker::descendants_from(&app.workers, name);
    if below.is_empty() {
        return None;
    }
    let names: Vec<&str> = below.iter().take(3).map(|w| &*w.name).collect();
    let more = if below.len() > names.len() {
        ", ..."
    } else {
        ""
    };
    let plural = if below.len() == 1 { "" } else { "s" };
    Some(format!(
        "Also {verb} its {} descendant{plural}: {}{more}",
        below.len(),
        names.join(", ")
    ))
}

fn draw_confirm_dialog(
    frame: &mut Frame,
    name: &str,
    width: usize,
    height: usize,
    confirm: &Confirm,
) {
    let fw = frame.width();
    let w = confirm.max_width.min(width.saturating_sub(6)).max(30);
    let h = 9 + usize::from(confirm.also.is_some());
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    if let Some(style) = confirm.verb_style {
        title.push(&[style], confirm.title);
        title.push_data(&[BOLD], name);
        title.push(&[style], "?");
    } else {
        title.push(&[BOLD], confirm.title);
        title.push_data(&[BOLD], name);
        title.push(&[BOLD], "?");
    }
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    if confirm.wrap_body {
        for (offset, part) in wrap(confirm.body, iw).iter().take(2).enumerate() {
            let mut body = Line::new(iw);
            body.push(&[MUTED], part);
            set_box_row(frame.rows_mut(), y + 3 + offset, fw, x, w, body);
        }
    } else {
        let mut body = Line::new(iw);
        body.push(&[MUTED], confirm.body);
        set_box_row(frame.rows_mut(), y + 3, fw, x, w, body);
    }
    if let Some(also) = &confirm.also {
        let mut line = Line::new(iw);
        line.push_data(&[YELLOW], also);
        set_box_row(frame.rows_mut(), y + 5, fw, x, w, line);
    }
    let mut actions = Line::new(iw);
    actions.push(&[confirm.key_style], "y");
    actions.push(&[MUTED], &format!(" {}   ", confirm.action));
    actions.push(&[FG], "esc");
    actions.push(&[MUTED], " cancel");
    set_box_row(frame.rows_mut(), y + h - 4, fw, x, w, actions);
}

pub(super) fn draw_confirm(frame: &mut Frame, app: &App, name: &str, width: usize, height: usize) {
    draw_confirm_dialog(
        frame,
        name,
        width,
        height,
        &Confirm {
            max_width: 60,
            title: "Close ",
            action: "close",
            verb_style: None,
            body: "The tmux session is closed. History stays listed.",
            wrap_body: false,
            key_style: GREEN,
            also: descendants_note(app, name, "closes"),
        },
    );
}

pub(super) fn draw_restart_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
    draw_confirm_dialog(
        frame,
        name,
        width,
        height,
        &Confirm {
            max_width: 68,
            title: "Restart ",
            action: "restart",
            verb_style: Some(YELLOW),
            body: "The current tmux session is closed and the harness starts again from its task.",
            wrap_body: true,
            key_style: GREEN,
            also: None,
        },
    );
}

pub(super) fn draw_delete_confirm(
    frame: &mut Frame,
    app: &App,
    name: &str,
    width: usize,
    height: usize,
) {
    draw_confirm_dialog(
        frame,
        name,
        width,
        height,
        &Confirm {
            max_width: 74,
            title: "Delete ",
            action: "delete",
            verb_style: Some(RED),
            body: "Removes the record permanently. The tmux session is closed first.",
            wrap_body: true,
            key_style: RED,
            also: descendants_note(app, name, "deletes"),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The row as it draws: every CSI sequence removed.
    fn plain(line: &Line) -> String {
        crate::util::display_safe(&line.text, false)
    }

    /// The text the row draws before the cursor block.
    fn before_block(line: &Line) -> String {
        let head = line.text.split("\x1b[7m").next().unwrap_or("");
        crate::util::display_safe(head, false)
    }

    /// What the reverse-video cursor block draws, escapes stripped.
    fn block(line: &Line) -> String {
        let Some(tail) = line.text.split("\x1b[7m").nth(1) else {
            return String::new();
        };
        crate::util::display_safe(tail.split("\x1b[27m").next().unwrap_or(""), false)
    }

    /// Whether `at` falls on a rendered-cluster boundary of `text`.
    fn is_cluster_boundary(text: &str, at: usize) -> bool {
        let mut off = 0;
        while off < at {
            let len = crate::util::cluster_len(&text[off..]);
            if len == 0 {
                return false;
            }
            off += len;
        }
        off == at
    }

    /// What the row draws must be a whole-cluster slice of the field's text.
    fn assert_whole_slice(text: &str, drawn: &str) {
        let at = text
            .find(drawn)
            .unwrap_or_else(|| panic!("{drawn:?} is not a slice of {text:?}"));
        assert!(
            is_cluster_boundary(text, at),
            "{drawn:?} starts inside a cluster"
        );
        assert!(
            is_cluster_boundary(text, at + drawn.len()),
            "{drawn:?} ends inside a cluster"
        );
    }

    /// A row must measure exactly the columns it draws, and never overflow.
    fn assert_fits(line: &Line, width: usize) -> usize {
        let drawn = plain(line);
        let cols = crate::util::display_width(&drawn);
        assert_eq!(
            cols, line.used,
            "drew {drawn:?} but accounted {cols} columns"
        );
        assert!(cols <= width, "{drawn:?} is {cols} columns in {width}");
        cols
    }

    /// A cursor lodged between `e` and its combining accent belongs to the
    /// following boundary: the mark stays with its base and the block is drawn.
    #[test]
    fn cursor_inside_a_cluster_keeps_the_mark_with_its_base() {
        let mut field = Field::new("cafe\u{301}");
        field.cursor = 4; // between `e` and U+0301
        let line = field_line(&field, 20, true, "");
        assert_eq!(plain(&line), "cafe\u{301} ", "mark split from its base");
        assert_eq!(before_block(&line), "cafe\u{301}");
        assert!(!block(&line).is_empty(), "the cursor block must be drawn");
        assert_fits(&line, 20);
        assert!(is_cluster_boundary(
            "cafe\u{301}",
            before_block(&line).len()
        ));
    }

    /// A flag pair and a ZWJ join are never cut between two pushes, and the
    /// cursor block always covers a column.
    #[test]
    fn flag_and_zwj_sequence_stay_whole() {
        let text = "🇫🇷🇩🇪👨‍👩‍👧abc";
        let mut field = Field::new(text);
        field.cursor = 6; // inside the ZWJ sequence
        let line = field_line(&field, 8, true, "");
        let drawn = plain(&line);
        assert_whole_slice(text, &drawn);
        assert!(drawn.contains("👨‍👩‍👧"), "ZWJ sequence cut: {drawn:?}");
        assert!(
            crate::util::display_width(&block(&line)) >= 1,
            "cursor lost"
        );
        assert!(
            is_cluster_boundary(text, before_block(&line).len()),
            "the cursor block starts inside a cluster"
        );
        assert_fits(&line, 8);

        // Narrower: the window scrolls, still by whole clusters.
        let line = field_line(&field, 6, true, "");
        let drawn = plain(&line);
        assert_whole_slice(text, &drawn);
        assert!(drawn.contains("👨‍👩‍👧"), "ZWJ sequence cut: {drawn:?}");
        assert_fits(&line, 6);
    }

    /// Columns are counted per cluster, so CJK text scrolls by whole glyphs.
    #[test]
    fn wide_text_scrolls_by_columns() {
        let field = Field::new("中文中文中文");
        let line = field_line(&field, 10, true, "");
        let drawn = plain(&line);
        assert!(drawn.len() < "中文中文中文".len(), "no scroll: {drawn:?}");
        assert!(drawn.ends_with(' '), "the cursor block must be drawn");
        assert_fits(&line, 10);
    }

    /// An empty focused field still shows a cursor; unfocused it shows the
    /// placeholder.
    #[test]
    fn empty_field_keeps_a_cursor() {
        let empty = Field::new("");
        let focused = field_line(&empty, 10, true, "hint");
        assert_eq!(plain(&focused), " ");
        assert_eq!(crate::util::display_width(&block(&focused)), 1);
        assert_fits(&focused, 10);

        let idle = field_line(&empty, 10, false, "hint");
        assert_eq!(plain(&idle), "hint");
        assert_fits(&idle, 10);
    }
}
