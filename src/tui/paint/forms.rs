//! The modal dialogs: the new-worker form and the three confirm boxes. Each
//! draws a `draw_box` and stamps its interior rows with [`set_box_row`].

use super::{Frame, App, NewAgentForm, FORM_MIN_SIZE, Line, BG_DIM, YELLOW, set_overlay_row, FAINT, draw_box, set_box_row, RED, ACCENT, BOLD, MUTED, FG, wrap, Field, GREEN};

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
    // The form has rows for the model and mx tools fields; below this the
    // info line and the error line would overlap the border.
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
    let h = 21;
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

    let pickable = app.cfg.enabled_harnesses().collect::<Vec<_>>();
    let Some(harness) = pickable.get(form.harness_idx) else {
        let mut line = Line::new(inner);
        line.push(&[RED], "No harness is configured.");
        stamp(frame, y, line);
        let mut hint = Line::new(inner);
        hint.push(&[FAINT], "esc close   edit .mx/config.toml");
        stamp(frame, y + h - 3, hint);
        return;
    };

    let mut header = Line::new(inner);
    header.push(&[ACCENT], "+");
    header.push(&[BOLD], " new worker");
    header.push(&[MUTED], "   isolated harness session");
    stamp(frame, y, header);

    let labels = ["name", "harness", "model", "task", "mx tools"];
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
            3 => row.append(&field_line(
                &form.task,
                field,
                focused,
                "what should it work on?",
            )),
            _ => row.append(&field_line(
                &form.mx_tools,
                field,
                focused,
                "all, parent-only, none, or a list",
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
        1 => format!(
            "harnesses: {}",
            pickable
                .iter()
                .map(|h| h.name.as_str())
                .collect::<Vec<_>>()
                .join(" / ")
        ),
        2 if harness.model_args.is_empty() => {
            "this harness takes no model on its command line (no model_args)".to_string()
        }
        2 if harness.models.is_empty() => {
            "model: harness default · configure models = [...] to list choices".to_string()
        }
        2 => format!("models: {}", harness.models.join(" / ")),
        4 => "mx tools: blank inherits from the parent; parent-only = message_parent".to_string(),
        _ => format!(
            "starts {} in a new tmux session · leave task empty to open it interactively",
            harness.label
        ),
    };
    for (offset, part) in wrap(&info, inner).into_iter().take(2).enumerate() {
        let mut line = Line::new(inner);
        line.push(&[FAINT], &part);
        stamp(frame, y + 15 + offset, line);
    }

    if let Some(err) = &form.error {
        let mut line = Line::new(inner);
        line.push(&[RED], err);
        stamp(frame, y + 17, line);
    }

    let mut actions = Line::new(inner);
    actions.push(
        &[FAINT],
        "tab next   shift-tab back   enter create   esc cancel",
    );
    stamp(frame, y + h - 3, actions);
}

/// One input field, scrolled by columns so a wide glyph never pushes the
/// cursor off the field.
pub(super) fn field_line(field: &Field, width: usize, focused: bool, placeholder: &str) -> Line {
    let mut line = Line::new(width);
    if field.text.is_empty() && !focused {
        line.push(&[FAINT], placeholder);
        return line;
    }
    let chars: Vec<char> = field.text.chars().collect();
    let cursor = field.cursor.min(chars.len());
    // Walk backwards once, accumulating columns, instead of remeasuring the
    // whole prefix each time the start moves (quadratic on long tasks).
    let mut start = cursor;
    let mut used = 0usize;
    let budget = width.saturating_sub(1);
    while start > 0 {
        let w = crate::util::char_width(chars[start - 1]);
        if used + w > budget {
            break;
        }
        used += w;
        start -= 1;
    }
    let before: String = chars[start..cursor].iter().collect();
    let cur = chars.get(cursor).copied().unwrap_or(' ').to_string();
    let rest: String = chars
        .iter()
        .skip(cursor + usize::from(cursor < chars.len()))
        .take(width)
        .collect();
    if focused {
        line.push(&[FG], &before);
        line.push(&["\x1b[7m"], &cur);
        line.push(&["\x1b[27m"], &rest);
    } else {
        line.push(&[FG], &format!("{before}{cur}{rest}"));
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
    let h = 9;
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
    let mut actions = Line::new(iw);
    actions.push(&[confirm.key_style], "y");
    actions.push(&[MUTED], &format!(" {}   ", confirm.action));
    actions.push(&[FG], "esc");
    actions.push(&[MUTED], " cancel");
    set_box_row(frame.rows_mut(), y + h - 4, fw, x, w, actions);
}

pub(super) fn draw_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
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
            body: "The tmux session is killed. History stays listed.",
            wrap_body: false,
            key_style: GREEN,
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
        },
    );
}

pub(super) fn draw_delete_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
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
        },
    );
}
