//! Frame composition and painting: every helper that renders a `Frame` or
//! builds its rows. State and key handling stay in `super`.
//!
//! The painters are split by concern: the row builders live in [`rows`], the
//! dialogs and the new-worker form in [`forms`], the full-screen overlays in
//! [`overlays`], and the word-wrap helper in [`text`]. Everything the rest of
//! the crate reaches through `paint::*` is re-exported here.

use super::{
    build_tree_index, help_window, log_scrollable, objective_count, shown_indices, tree_rows,
    tree_rows_filtered, unread_for, App, Field, Frame, NewAgentForm, Screen, TreeRow, ACCENT,
    BG_BAR, BG_BOX, BG_DIM, BG_TOAST, BLUE, BOLD, FAINT, FG, FORM_MIN_SIZE, GREEN, HELP_ROWS,
    MUTED, RED, RESET, SEL_BG, YELLOW,
};
pub(super) use crate::util::{cluster_len, display_width, human_age, shorten_path};
use std::fmt::Write as _;

mod forms;
mod overlays;
mod rows;
mod text;

pub(super) use self::text::wrap;

/// Write `frame` to `out`, skipping every row identical to `prev`. An idle
/// dashboard therefore writes nothing at all.
pub(crate) fn paint(frame: &Frame, prev: Option<&Frame>, out: &mut String) {
    let reshaped = prev.is_none_or(|p| p.width != frame.width || p.height != frame.height);
    for row in 0..frame.height {
        let text = frame.row(row);
        if !reshaped && prev.map(|p| p.row(row)) == Some(text) {
            continue;
        }
        place(out, row + 1, 1, text);
    }
}

/// Drop the colours from painted output, for `NO_COLOR`. Every colour of the
/// palette is a `38;5` or `48;5` sequence of its own; bold, reverse video and
/// the cursor moves stay, so the selection and the text cursor still show.
pub(crate) fn strip_colors(out: &mut String) {
    let mut plain = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(at) = rest.find("\x1b[") {
        let (text, sequence) = rest.split_at(at);
        plain.push_str(text);
        let coloured = sequence.starts_with("\x1b[38;5;") || sequence.starts_with("\x1b[48;5;");
        let end = if coloured { sequence.find('m') } else { None };
        if let Some(end) = end {
            rest = &sequence[end + 1..];
        } else {
            plain.push_str("\x1b[");
            rest = &sequence[2..];
        }
    }
    plain.push_str(rest);
    *out = plain;
}

/// Build the screen one row at a time, leaving no row empty: a composed frame
/// always overwrites the previous one, so nothing can linger from a past view.
/// The one-shot composition the tests and the first frame use; the dashboard
/// itself composes into a reused frame through [`compose_into`].
#[cfg(test)]
pub(crate) fn compose(app: &App, width: usize, height: usize) -> Frame {
    let mut frame = Frame::new(width, height);
    compose_into(app, width, height, &mut frame);
    frame
}

/// The same picture as [`compose`], composed into an existing frame.
///
/// The dashboard keeps two frames alive and alternates between them, so a
/// repaint reuses every row allocation it made last time instead of building a
/// fresh `String` per row. `compose` is the one-shot wrapper the tests and the
/// first frame use.
pub(crate) fn compose_into(app: &App, width: usize, height: usize, frame: &mut Frame) {
    frame.reset(width, height);
    if width < 48 || height < 12 {
        // Below the layout minimum there is no dashboard to draw, but every
        // row must still cover the screen: an empty row paints as a bare
        // cursor move, which erases nothing, so shrinking a running dashboard
        // onto a too-small terminal would leave the previous, wider frame's
        // cells visible underneath the notice.
        for row in 0..height {
            frame.put_blank(row, "");
        }
        let mut line = Line::new(width);
        line.push(&[BOLD], &format!("need 48x12, got {width}x{height}"));
        frame.put_line(1.min(height.saturating_sub(1)), line);
        return;
    }
    draw_header(frame, app, width);
    let body_top = 2;
    let footer_row = height - 1;
    // Rows `body_top .. footer_row` are the body, so the height is the gap
    // between them. Short-changing it by one leaves the row above the key bar
    // uncomposed, and an uncomposed row keeps the previous frame's pixels.
    let body_height = footer_row - body_top;
    if matches!(app.screen, Screen::Browse) {
        // The minimum is 48x12, so a drawn frame always has body_height >= 9:
        // the list always fits and there is no short-body path to blank. The
        // worker list takes the full width, and it composes straight into the
        // frame's own rows: staging them in a `Vec<String>` copied every row
        // twice per frame and allocated a fresh one for each.
        let shown = shown_indices(app);
        let shown = shown.as_deref();
        rows::draw_workers(
            frame.body_mut(body_top, footer_row),
            app,
            width,
            body_height,
            shown,
        );
    } else {
        // An overlay owns the whole screen: rather than composing the panes
        // and painting over them, the rows under the box are stamped as one
        // dimmed background. Same picture, a fraction of the work.
        for row in 0..footer_row {
            frame.put_blank(row, BG_DIM);
        }
    }
    match &app.screen {
        Screen::Browse => {}
        Screen::New(form) => forms::draw_new_form(frame, app, form, width, height),
        Screen::ConfirmRestart(name) => {
            forms::draw_restart_confirm(frame, name, width, height);
        }
        Screen::ConfirmKill(name) => forms::draw_confirm(frame, app, name, width, height),
        Screen::ConfirmDelete(name) => {
            forms::draw_delete_confirm(frame, app, name, width, height);
        }
        Screen::Help { scroll } => overlays::draw_help(frame, width, height, *scroll),
        Screen::Log => overlays::draw_log(frame, app, width, height),
    }
    // Footer last: an overlay is drawn over the body, so the key bar and the
    // toast must be composed after it.
    draw_footer(frame, app, width, height);
}

fn draw_header(frame: &mut Frame, app: &App, width: usize) {
    let mut left = Line::new(width);
    left.push_data(&[BOLD, ACCENT], "mx");
    left.push(&[MUTED], "  ");
    left.push_data(
        &[MUTED],
        &shorten_path(&app.root.display().to_string(), width / 3),
    );
    // Appended below `Line::finish`, after the width accounting: an embedded
    // escape or newline would reach the terminal verbatim. `display_safe`
    // flattens newlines the way `push_display` does, keeping this row one row.
    let right = if app.orchestrator.is_empty() {
        format!("workers {}", app.workers.len())
    } else {
        format!(
            "orchestrator {}",
            crate::util::display_safe(&app.orchestrator, false)
        )
    };
    let right_w = display_width(&right);
    // Only show the right-hand label when it cannot collide with the path.
    let right = if width > right_w + left.used + 6 {
        right
    } else {
        String::new()
    };
    // Clearing the label is the only case that changes its width; reuse the
    // walk above instead of measuring the same text a second time.
    let right_w = if right.is_empty() { 0 } else { right_w };
    // The left half is finished at exactly the columns the label does not use,
    // so the bar is one row wide. Padding it to `width` and appending would
    // wrap the label onto the row below.
    let mut text = Line::new(width.saturating_sub(right_w));
    text.append(&left);
    let mut text = text.finish(BG_BAR);
    if !right.is_empty() {
        text.push_str(MUTED);
        text.push_str(&right);
        text.push_str(RESET);
    }
    frame.put(0, text);
    let mut rule = Line::new(width);
    rule.push(&[FAINT], &"─".repeat(width));
    frame.put(1, rule.finish(""));
}

pub(super) fn footer_keys(app: &App, width: usize) -> &'static str {
    let full = match &app.screen {
        Screen::Browse if app.filtering => "enter apply  esc clear cancel",
        Screen::Browse => {
            // `enter` attaches to the session (and `o` does the same), so the
            // bar must not call it a jump: nothing here scrolls a view.
            "j/k move  enter attach  i type  / filter  ? help  n new  r restart  d done  P pause  x close  X delete  L log  q quit"
        }
        // In the task field Enter is a new line, so only ctrl-s creates.
        Screen::New(form) if form.focus == 3 => {
            "tab field  enter new line  ctrl-s create  esc cancel"
        }
        Screen::New(_) => "tab field  h/l harness  enter create  esc cancel",
        Screen::ConfirmRestart(_) => "y restart  esc cancel",
        Screen::ConfirmKill(_) => "y confirm  esc cancel",
        Screen::ConfirmDelete(_) => "y delete permanently  esc cancel",
        Screen::Help { .. } => "? toggle  esc close  pgup/pgdn scroll",
        Screen::Log if log_scrollable(app) => {
            "pgup/pgdn scroll  home/end oldest/newest  L / esc close"
        }
        Screen::Log => "L / esc close",
    };
    if display_width(full) + 2 <= width {
        return full;
    }
    match &app.screen {
        Screen::Browse if app.filtering => "enter  esc",
        // `X` destroys a record: no bar shows it without saying so.
        Screen::Browse if width >= 72 => {
            "j/k  enter attach  i type  n new  x close  X delete  ? help  q quit"
        }
        Screen::Browse if width >= 40 => "j/k  enter  i  n  x  X delete  ?  q",
        Screen::Browse if width >= 24 => "j/k  enter  n  ?  q",
        Screen::Browse => "j/k n ? q",
        Screen::New(form) if width >= 24 && form.focus == 3 => "tab  ctrl-s  esc",
        Screen::New(_) if width >= 24 => "tab  enter  esc",
        Screen::New(_) => "enter esc",
        Screen::ConfirmRestart(_) | Screen::ConfirmKill(_) | Screen::ConfirmDelete(_) => "y  esc",
        Screen::Help { .. } if width >= 24 => "?  esc  pgup/pgdn",
        Screen::Help { .. } => "?  esc",
        Screen::Log if log_scrollable(app) && width >= 40 => "pgup/pgdn  L / esc  close",
        Screen::Log => "esc close",
    }
}

fn draw_footer(frame: &mut Frame, app: &App, width: usize, height: usize) {
    // A toast shares the bottom line: reserve room for it before choosing the
    // key bar variant, otherwise a long bar hides the message.
    let reserved = if app.toast.is_some() {
        width.saturating_sub(width / 3).max(24)
    } else {
        width
    };
    // One `Line` for the whole bar: the toast takes whatever the key run left
    // over. Measuring the two pieces separately and concatenating their styled
    // strings is what let this row grow past `width` and wrap the screen.
    let mut line = Line::new(width);
    if app.input.is_some() {
        line.append(&typing_banner(app, reserved.min(width)));
    } else {
        line.push(&[BG_BAR], &format!(" {}", footer_keys(app, reserved)));
    }
    if let Some((msg, _)) = &app.toast {
        let rest = width.saturating_sub(line.used);
        if rest >= 6 {
            let mut toast = Line::new(rest);
            toast.push_data(&[BG_TOAST, FG], &format!(" {msg} "));
            toast.pad(BG_TOAST);
            line.append(&toast);
        }
    }
    frame.put(height - 1, line.finish(BG_BAR));
}

/// The bar while typing mode is on, in place of the keys: none of them is a
/// command then, and the reader must see where the text goes.
fn typing_banner(app: &App, width: usize) -> Line {
    let mut line = Line::new(width);
    if let Some(worker) = app.typing_target() {
        let hint = "  esc stops ";
        line.push(&[BG_BAR, ACCENT, BOLD], " TYPING → ");
        // The name gives way first: the way out must stay on screen.
        let mut name = Line::new(width.saturating_sub(line.used + hint.len()));
        name.push_data(&[BG_BAR, ACCENT, BOLD], &worker.name);
        line.append(&name);
        line.push(&[RESET, BG_BAR], hint);
    } else {
        line.push(&[BG_BAR, RED, BOLD], " TYPING STOPPED");
        line.push(&[RESET, BG_BAR], "  esc leaves ");
    }
    line
}

/// One terminal row that tracks the visible width of styled text. Text that is
/// already sanitised (literals, numbers, wrapped task lines) goes through
/// `push`; anything that comes from a worker record, the config or the file
/// system goes through `push_data`, which sanitises as it copies.
pub(super) struct Line {
    text: String,
    used: usize,
    width: usize,
}

impl Line {
    pub(super) fn new(width: usize) -> Line {
        Line {
            // A full row is `width` visible columns plus the SGR prefixes and
            // the reset; starting at that size turns the four or five growth
            // reallocations a `String::new` row paid into one allocation.
            text: String::with_capacity(width + 32),
            used: 0,
            width,
        }
    }

    /// Append trusted text under one or more style prefixes. Callers keep the
    /// text free of control characters, and `push_bounded` runs it through the
    /// sanitizer anyway, so a name lifted from a state file into a dialog title
    /// cannot smuggle an escape sequence or a tab into the row. The prefixes
    /// are dropped together when nothing fitted.
    pub(super) fn push<S: AsRef<str>>(&mut self, style: &[S], text: &str) {
        if text.is_empty() {
            return;
        }
        let before = self.text.len();
        for style in style {
            self.text.push_str(style.as_ref());
        }
        let used_before = self.used;
        self.push_bounded(text);
        if self.used == used_before {
            // Nothing fitted: drop the styles we just opened.
            self.text.truncate(before);
        }
    }

    /// Append untrusted text under one or more style prefixes: escape sequences
    /// are stripped and the prefix is clipped to the remaining columns in one
    /// pass, no temporary String.
    pub(super) fn push_data<S: AsRef<str>>(&mut self, style: &[S], text: &str) {
        if self.used >= self.width || text.is_empty() {
            return;
        }
        let before = self.text.len();
        for style in style {
            self.text.push_str(style.as_ref());
        }
        let added =
            crate::util::push_display(&mut self.text, text, self.width.saturating_sub(self.used));
        self.used += added;
        let prefix: usize = style.iter().map(|s| s.as_ref().len()).sum();
        if self.text.len() == before + prefix {
            self.text.truncate(before);
        }
    }

    /// Append trusted text, clipped to the remaining columns.
    ///
    /// The clip walks rendered *clusters*, not characters: a variation
    /// selector inside `❤️`, a ZWJ join inside `👨‍👩` or a regional-indicator
    /// pair inside a flag occupy fewer or more columns than the sum of their
    /// code points. Counting per character let such a row measure shorter
    /// than it drew, so the terminal wrapped it and the next row's cursor
    /// placement overwrote only part of the debris. Sharing `push_display`
    /// keeps `used` equal to `util::display_width` of what was emitted.
    fn push_bounded(&mut self, text: &str) {
        let added =
            crate::util::push_display(&mut self.text, text, self.width.saturating_sub(self.used));
        self.used += added;
    }

    pub(super) fn spaces(&mut self, n: usize) {
        let n = n.min(self.width.saturating_sub(self.used));
        if n == 0 {
            return;
        }
        push_blanks(&mut self.text, n);
        self.used += n;
    }

    /// Move another row's content into this one, clipped to this row's
    /// remaining width (TUI-02). Used where a field is built on its own
    /// budget and then positioned inside a wider row: handing over the
    /// text and the column count keeps the accounting exact (re-parsing
    /// the styled text would miscount the escape bytes).
    ///
    /// The clip is the last line of defence for rows whose *prefix* can
    /// eat the whole frame — a deep tree row at 48 columns, where the
    /// guides alone exceed the width and the status word appended
    /// afterwards used to push the row past the frame so the terminal
    /// wrapped it. Whole `other` fits: handed over verbatim. Otherwise
    /// the styled text is walked escape-by-escape and cluster-by-
    /// cluster: an SGR sequence is only committed once the visible
    /// cluster after it fits, so the clip never leaks a style whose
    /// text was cut, and never splits a cluster (a VS16, a ZWJ join, a
    /// flag pair) the way `push_display` itself would not.
    pub(super) fn append(&mut self, other: &Line) {
        let remaining = self.width.saturating_sub(self.used);
        if remaining == 0 || other.used == 0 {
            return;
        }
        if other.used <= remaining {
            self.text.push_str(&other.text);
            self.used += other.used;
            return;
        }
        let mut used = 0usize;
        let mut pending_escapes = String::new();
        let mut rest = other.text.as_str();
        while !rest.is_empty() && used < remaining {
            if let Some(after) = rest.strip_prefix('\x1b') {
                // Copy one escape sequence whole into the pending styles:
                // CSI runs to its final byte (0x40..=0x7e); anything else
                // is taken as a two-byte sequence. `Line` text only ever
                // carries SGR CSI sequences, but the walk stays total.
                let end = if let Some(csi) = after.strip_prefix('[') {
                    let final_at = csi
                        .find(|c: char| ('\x40'..='\x7e').contains(&c))
                        .map_or(csi.len(), |i| {
                            i + csi[i..].chars().next().map_or(1, char::len_utf8)
                        });
                    2 + final_at
                } else {
                    1 + after.chars().next().map_or(0, char::len_utf8)
                };
                pending_escapes.push_str(&rest[..end.min(rest.len())]);
                rest = &rest[end.min(rest.len())..];
                continue;
            }
            let cluster_len = cluster_len(rest);
            if cluster_len == 0 {
                break;
            }
            let cluster = &rest[..cluster_len];
            let w = display_width(cluster);
            if used + w > remaining {
                break;
            }
            self.text.push_str(&pending_escapes);
            pending_escapes.clear();
            self.text.push_str(cluster);
            used += w;
            rest = &rest[cluster_len..];
        }
        self.used += used;
    }

    /// Fill the remaining columns with `bg`. A row handed to a wider one with
    /// `append` must be full width itself, or the pieces after it land short.
    pub(super) fn pad(&mut self, bg: &str) {
        if self.used >= self.width {
            return;
        }
        if !bg.is_empty() {
            self.text.push_str(bg);
        }
        self.spaces(self.width.saturating_sub(self.used));
    }

    /// Pad to the frame width with `bg`, so a row always covers what the
    /// previous frame left behind.
    pub(super) fn finish(mut self, bg: &str) -> String {
        self.pad(bg);
        self.text.push_str(RESET);
        self.text
    }

    /// Append the finished row to `out` instead of handing back a fresh
    /// `String`. The dashboard recomposes a whole frame on every repaint, so a
    /// new allocation per row is the hot path's largest allocator cost: a
    /// reused `out` keeps the previous frame's capacity and grows to the widest
    /// row once, not once per frame. The caller owns the buffer and decides
    /// whether to clear it first.
    pub(super) fn append_into(mut self, bg: &str, out: &mut String) {
        self.pad(bg);
        out.push_str(&self.text);
        out.push_str(RESET);
    }
}
/// The one blank-fill path: append `n` spaces to `text`. Every place that pads
/// a row with blanks goes through here, so the fill cannot drift between sites.
pub(super) fn push_blanks(text: &mut String, n: usize) {
    text.extend(std::iter::repeat_n(' ', n));
}

/// A body row that is always exactly the frame width: optional background,
/// then blanks, then a reset so the row cannot bleed into the next one.
/// Written into the row's own buffer, so a repaint keeps the allocation.
pub(super) fn blank_row_into(text: &mut String, width: usize, bg: &str) {
    text.clear();
    text.push_str(bg);
    push_blanks(text, width);
    text.push_str(RESET);
}

/// Blank every row the painters never wrote, in place. The body painters used
/// to pre-blank the whole pane and then overwrite most of it; writing only the
/// rows that are still empty keeps the "every row is exactly `width`" invariant
/// without allocating a blank for rows that are about to be replaced. A written
/// row is never empty (`Line::finish` always appends a reset), so an empty slot
/// is exactly an unwritten one.
pub(super) fn blank_unwritten(rows: &mut [String], width: usize) {
    for row in rows.iter_mut() {
        if row.is_empty() {
            blank_row_into(row, width, "");
        }
    }
}

/// Write `line` into `row` at column `x` (1-based), leaving the margins
/// dimmed. Overlays are composed as complete rows, never as patches, so a
/// frame diff cannot mistake an overlay for the screen underneath it.
pub(super) fn set_overlay_row(
    rows: &mut [String],
    row: usize,
    width: usize,
    x: usize,
    w: usize,
    line: Line,
    bg: &str,
) {
    if x == 0 || w == 0 {
        return;
    }
    let Some(slot) = rows.get_mut(row) else {
        return;
    };
    slot.clear();
    slot.push_str(BG_DIM);
    push_blanks(slot, x - 1);
    line.append_into(bg, slot);
    let covered = x - 1 + w;
    if covered < width {
        slot.push_str(BG_DIM);
        push_blanks(slot, width - covered);
        slot.push_str(RESET);
    }
}

/// Stamp one row of a box: the interior line, framed by the box sides.
/// Composing the whole row, borders included, keeps a frame diff honest and
/// lets two painters share a row (a label and its value, say) without the
/// second one erasing the first.
pub(super) fn set_box_row(
    rows: &mut [String],
    row: usize,
    frame_width: usize,
    x: usize,
    w: usize,
    interior: Line,
) {
    let bg = BG_BOX;
    let mut interior = interior;
    interior.pad(bg);
    let mut line = Line::new(w);
    line.push(&[bg, ACCENT], "│");
    line.push(&[bg], " ");
    line.append(&interior);
    line.push(&[bg], " ");
    line.push(&[bg, ACCENT], "│");
    set_overlay_row(rows, row, frame_width, x, w, line, bg);
}

/// A box occupying columns `x..x+w` and rows `y..y+h` (both 1-based).
pub(super) fn draw_box(rows: &mut [String], width: usize, x: usize, y: usize, w: usize, h: usize) {
    if w < 2 || h < 2 {
        return;
    }
    for offset in 0..h {
        let mut line = Line::new(w);
        if offset == 0 {
            line.push(&[BG_BOX, ACCENT], "┌");
            line.push(&[BG_BOX, ACCENT], &"─".repeat(w - 2));
            line.push(&[BG_BOX, ACCENT], "┐");
        } else if offset == h - 1 {
            line.push(&[BG_BOX, ACCENT], "└");
            line.push(&[BG_BOX, ACCENT], &"─".repeat(w - 2));
            line.push(&[BG_BOX, ACCENT], "┘");
        } else {
            set_box_row(
                rows,
                y - 1 + offset,
                width,
                x,
                w,
                Line::new(w.saturating_sub(4)),
            );
            continue;
        }
        set_overlay_row(rows, y - 1 + offset, width, x, w, line, BG_BOX);
    }
}

pub(super) fn put_row(rows: &mut [String], index: usize, line: Line) {
    if let Some(slot) = rows.get_mut(index) {
        slot.clear();
        line.append_into("", slot);
    }
}

pub(super) fn place(buf: &mut String, row: usize, col: usize, line: &str) {
    buf.push_str("\x1b[");
    write!(buf, "{row}").unwrap();
    buf.push(';');
    write!(buf, "{col}").unwrap();
    buf.push('H');
    buf.push_str(line);
}

pub(super) fn status_style(status: &str) -> (&'static str, &'static str) {
    match status {
        "running" => ("●", GREEN),
        "waiting" => ("◐", YELLOW),
        "done" => ("✓", BLUE),
        "error" => ("✕", RED),
        "paused" => ("Ⅱ", YELLOW),
        "killed" | "exited" => ("○", FAINT),
        _ => ("●", MUTED),
    }
}
