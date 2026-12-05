//! Frame composition and painting: every helper that renders a `Frame` or
//! builds its rows. State and key handling stay in `super`.

use super::*;
use crate::registry::Worker;
pub(super) use crate::util::{display_width, human_age, shorten_path};

/// Narrowest the panel column may get, and the widest it grows to.
const PANEL_MIN_WIDTH: usize = 24;
const PANEL_MAX_WIDTH: usize = 48;

/// Write `frame` to `out`, skipping every row identical to `prev`. An idle
/// dashboard therefore writes nothing at all.
pub fn paint(frame: &Frame, prev: Option<&Frame>, out: &mut String) {
    let reshaped = prev
        .map(|p| p.width != frame.width || p.height != frame.height)
        .unwrap_or(true);
    for row in 0..frame.height {
        let text = frame.row(row);
        if !reshaped && prev.map(|p| p.row(row)) == Some(text) {
            continue;
        }
        place(out, row + 1, 1, text);
    }
}

/// Build the screen one row at a time, leaving no row empty: a composed frame
/// always overwrites the previous one, so nothing can linger from a past view.
pub fn compose(app: &App, width: usize, height: usize) -> Frame {
    let mut frame = Frame::new(width, height);
    if width < 48 || height < 12 {
        // Below the layout minimum there is no dashboard to draw, but every
        // row must still cover the screen: an empty row paints as a bare
        // cursor move, which erases nothing, so shrinking a running dashboard
        // onto a too-small terminal would leave the previous, wider frame's
        // cells visible underneath the notice.
        for row in 0..height {
            frame.put(row, blank_row(width, ""));
        }
        let mut line = Line::new(width);
        line.push(BOLD, &format!("need 48x12, got {}x{}", width, height));
        frame.put(1.min(height.saturating_sub(1)), line.finish(""));
        return frame;
    }
    draw_header(&mut frame, app, width);
    let body_top = 2;
    let footer_row = height - 1;
    // Rows `body_top .. footer_row` are the body, so the height is the gap
    // between them. Short-changing it by one leaves the row above the key bar
    // uncomposed, and an uncomposed row keeps the previous frame's pixels.
    let body_height = footer_row - body_top;
    if !matches!(app.screen, Screen::Browse) {
        // An overlay owns the whole screen: rather than composing the panes
        // and painting over them, the rows under the box are stamped as one
        // dimmed background. Same picture, a fraction of the work.
        for row in 0..footer_row {
            frame.put(row, blank_row(width, BG_DIM));
        }
    } else {
        // The minimum is 48x12, so a drawn frame always has body_height >= 9:
        // the list always fits and there is no short-body path to blank. The
        // worker list takes the full width.
        let mut rows = vec![String::new(); body_height];
        let shown = shown_indices(app);
        let shown = shown.as_deref();
        // The panel column takes the right of the body; the list keeps the
        // rest, so each is composed at its own width and concatenated.
        let panel_w = panel_column_width(app, width);
        draw_agents(&mut rows, app, width - panel_w, body_height, shown);
        if panel_w > 0 {
            for (offset, row) in rows.iter_mut().enumerate() {
                let cell = panel_cell(app, offset, panel_w);
                row.push_str(&cell.finish(BG_BOX));
            }
        }
        for (offset, line) in rows.into_iter().enumerate() {
            frame.put(body_top + offset, line);
        }
    }
    match &app.screen {
        Screen::Browse => {}
        Screen::New(form) => draw_new_form(&mut frame, app, form, width, height),
        Screen::ConfirmRestart(name) => draw_restart_confirm(&mut frame, name, width, height),
        Screen::ConfirmKill(name) => draw_confirm(&mut frame, name, width, height),
        Screen::ConfirmDelete(name) => draw_delete_confirm(&mut frame, name, width, height),
        Screen::Help => draw_help(&mut frame, width, height),
        Screen::Log => draw_log(&mut frame, app, width, height),
        Screen::Panels => draw_panels(&mut frame, app, width, height),
    }
    // Footer last: an overlay is drawn over the body, so the key bar and the
    // toast must be composed after it.
    draw_footer(&mut frame, app, width, height);
    frame
}

fn draw_header(frame: &mut Frame, app: &App, width: usize) {
    let mut left = Line::new(width);
    left.push_data(&format!("{}{}", BOLD, ACCENT), "multiplexeur");
    left.push(MUTED, "  ");
    left.push_data(
        MUTED,
        &shorten_path(&app.root.display().to_string(), width / 3),
    );
    // The orchestrator name comes from config, the environment or a tmux
    // session name; it is appended below `Line::finish`, after the width
    // accounting, so an embedded escape would reach the terminal verbatim.
    let right = if app.orchestrator.is_empty() {
        format!("workers {}", app.workers.len())
    } else {
        format!(
            "orchestrator {}",
            crate::util::sanitize_terminal_text(&app.orchestrator)
        )
    };
    let right_w = display_width(&right);
    // Only show the right-hand label when it cannot collide with the path.
    let right = if width > right_w + left.used + 6 {
        right
    } else {
        String::new()
    };
    let right_w = display_width(&right);
    // The left half is finished at exactly the columns the label does not use,
    // so the bar is one row wide. Padding it to `width` and appending would
    // wrap the label onto the row below.
    let mut text = Line::new(width.saturating_sub(right_w));
    text.append(left);
    let mut text = text.finish(BG_BAR);
    if !right.is_empty() {
        text.push_str(MUTED);
        text.push_str(&right);
        text.push_str(RESET);
    }
    frame.put(0, text);
    let mut rule = Line::new(width);
    rule.push(FAINT, &"─".repeat(width));
    frame.put(1, rule.finish(""));
}

pub(super) fn footer_keys(app: &App, width: usize) -> &'static str {
    let full = match &app.screen {
        Screen::Browse if app.filtering => "enter apply  esc clear cancel",
        Screen::Browse => {
            "j/k move  enter jump  / filter  ? help  n new  r restart  d done  p panels  P pause  x kill  X delete  q quit"
        }
        Screen::New(_) => "tab field  h/l harness  enter create  esc cancel",
        Screen::ConfirmRestart(_) => "y restart  esc cancel",
        Screen::ConfirmKill(_) => "y confirm  esc cancel",
        Screen::ConfirmDelete(_) => "y delete permanently  esc cancel",
        Screen::Help => "? toggle  esc close",
        Screen::Log if log_scrollable(app) => {
            "pgup/pgdn scroll  home/end oldest/newest  L / esc close"
        }
        Screen::Log => "L / esc close",
        Screen::Panels => "p / esc close",
    };
    if display_width(full) + 2 <= width {
        return full;
    }
    match &app.screen {
        Screen::Browse if width >= 40 => "j/k  enter  n  x  X  q",
        Screen::Browse if width >= 24 => "j/k  enter  n  q",
        Screen::Browse => "j/k n q",
        Screen::New(_) if width >= 24 => "tab  enter  esc",
        Screen::New(_) => "enter esc",
        Screen::ConfirmRestart(_) | Screen::ConfirmKill(_) | Screen::ConfirmDelete(_) => "y  esc",
        Screen::Help => "?  esc",
        Screen::Log if log_scrollable(app) && width >= 40 => "pgup/pgdn  L / esc  close",
        Screen::Log => "esc close",
        Screen::Panels => "p / esc close",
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
    let keys = footer_keys(app, reserved);
    // One `Line` for the whole bar: the toast takes whatever the key run left
    // over. Measuring the two pieces separately and concatenating their styled
    // strings is what let this row grow past `width` and wrap the screen.
    let mut line = Line::new(width);
    line.push(BG_BAR, &format!(" {}", keys));
    if let Some((msg, _)) = &app.toast {
        let rest = width.saturating_sub(line.used);
        if rest >= 6 {
            let mut toast = Line::new(rest);
            toast.push_data(&format!("{}{}", BG_TOAST, FG), &format!(" {} ", msg));
            toast.pad(BG_TOAST);
            line.append(toast);
        }
    }
    frame.put(height - 1, line.finish(BG_BAR));
}

/// One terminal row that tracks the visible width of styled text. Text that is
/// already sanitised (literals, numbers, wrapped task lines) goes through
/// `push`; anything that comes from a worker record, the config or the file
/// system goes through `push_data`, which sanitises as it copies.
struct Line {
    text: String,
    used: usize,
    width: usize,
}

impl Line {
    fn new(width: usize) -> Line {
        Line {
            text: String::new(),
            used: 0,
            width,
        }
    }

    /// Append trusted text. Callers keep it free of control characters, and
    /// `push_bounded` runs it through the sanitizer anyway, so a name lifted
    /// from a state file into a dialog title cannot smuggle an escape
    /// sequence or a tab into the row.
    fn push(&mut self, style: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        if style.is_empty() {
            self.push_bounded(text);
        } else {
            self.text.push_str(style);
            let used_before = self.used;
            self.push_bounded(text);
            if self.used == used_before {
                // Nothing fitted: drop the style we just opened.
                self.text.truncate(self.text.len() - style.len());
            }
        }
    }

    /// Append untrusted text: escape sequences are stripped and the prefix is
    /// clipped to the remaining columns in one pass, no temporary String.
    fn push_data(&mut self, style: &str, text: &str) {
        if self.used >= self.width || text.is_empty() {
            return;
        }
        let before = self.text.len();
        self.text.push_str(style);
        let added =
            crate::util::push_display(&mut self.text, text, self.width.saturating_sub(self.used));
        self.used += added;
        if self.text.len() == before + style.len() {
            self.text.truncate(before);
        }
    }

    /// Trusted text under two style prefixes, without the
    /// `format!("{}{}", a, b)` String the row path used to build.
    /// The prefixes are dropped together when nothing fitted, exactly as
    /// `push` drops a single one.
    fn push2(&mut self, a: &str, b: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        let before = self.text.len();
        self.text.push_str(a);
        self.text.push_str(b);
        let used_before = self.used;
        self.push_bounded(text);
        if self.used == used_before {
            self.text.truncate(before);
        }
    }

    /// Untrusted text under two style prefixes: sanitised as it is copied, by
    /// the same `push_display` `push_data` uses.
    fn push_data2(&mut self, a: &str, b: &str, text: &str) {
        if self.used >= self.width || text.is_empty() {
            return;
        }
        let before = self.text.len();
        self.text.push_str(a);
        self.text.push_str(b);
        let added =
            crate::util::push_display(&mut self.text, text, self.width.saturating_sub(self.used));
        self.used += added;
        if self.text.len() == before + a.len() + b.len() {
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

    fn spaces(&mut self, n: usize) {
        let n = n.min(self.width.saturating_sub(self.used));
        if n == 0 {
            return;
        }
        self.text.extend(std::iter::repeat(' ').take(n));
        self.used += n;
    }

    /// Move another row's content into this one. Used where a field is built
    /// on its own budget and then positioned inside a wider row: handing over
    /// the text and the column count keeps the accounting exact (re-parsing
    /// the styled text would miscount the escape bytes).
    fn append(&mut self, other: Line) {
        self.text.push_str(&other.text);
        self.used += other.used;
    }

    /// Fill the remaining columns with `bg`. A row handed to a wider one with
    /// `append` must be full width itself, or the pieces after it land short.
    fn pad(&mut self, bg: &str) {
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
    fn finish(mut self, bg: &str) -> String {
        self.pad(bg);
        self.text.push_str(RESET);
        self.text
    }
}
/// A body row that is always exactly the frame width: optional background,
/// then blanks, then a reset so the row cannot bleed into the next one.
fn blank_row(width: usize, bg: &str) -> String {
    let mut text = String::with_capacity(bg.len() + width + RESET.len());
    text.push_str(bg);
    for _ in 0..width {
        text.push(' ');
    }
    text.push_str(RESET);
    text
}

/// Blank every row the painters never wrote, in place. The body painters used
/// to pre-blank the whole pane and then overwrite most of it; writing only the
/// rows that are still empty keeps the "every row is exactly `width`" invariant
/// without allocating a blank for rows that are about to be replaced. A written
/// row is never empty (`Line::finish` always appends a reset), so an empty slot
/// is exactly an unwritten one.
fn blank_unwritten(rows: &mut [String], width: usize) {
    for row in rows.iter_mut() {
        if row.is_empty() {
            *row = blank_row(width, "");
        }
    }
}

/// Write `line` into `row` at column `x` (1-based), leaving the margins
/// dimmed. Overlays are composed as complete rows, never as patches, so a
/// frame diff cannot mistake an overlay for the screen underneath it.
fn set_overlay_row(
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
    let mut text = String::with_capacity(BG_DIM.len() + x + w + RESET.len());
    text.push_str(BG_DIM);
    for _ in 0..x - 1 {
        text.push(' ');
    }
    text.push_str(&line.finish(bg));
    let covered = x - 1 + w;
    if covered < width {
        text.push_str(BG_DIM);
        for _ in 0..width - covered {
            text.push(' ');
        }
        text.push_str(RESET);
    }
    *slot = text;
}

/// Stamp one row of a box: the interior line, framed by the box sides.
/// Composing the whole row, borders included, keeps a frame diff honest and
/// lets two painters share a row (a label and its value, say) without the
/// second one erasing the first.
fn set_box_row(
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
    line.push(&format!("{}{}", bg, ACCENT), "│");
    line.push(bg, " ");
    line.append(interior);
    line.push(bg, " ");
    line.push(&format!("{}{}", bg, ACCENT), "│");
    set_overlay_row(rows, row, frame_width, x, w, line, bg);
}

/// A box occupying columns `x..x+w` and rows `y..y+h` (both 1-based).
fn draw_box(rows: &mut [String], width: usize, x: usize, y: usize, w: usize, h: usize) {
    if w < 2 || h < 2 {
        return;
    }
    for offset in 0..h {
        let mut line = Line::new(w);
        if offset == 0 {
            line.push(&format!("{}{}", BG_BOX, ACCENT), "┌");
            line.push(&format!("{}{}", BG_BOX, ACCENT), &"─".repeat(w - 2));
            line.push(&format!("{}{}", BG_BOX, ACCENT), "┐");
        } else if offset == h - 1 {
            line.push(&format!("{}{}", BG_BOX, ACCENT), "└");
            line.push(&format!("{}{}", BG_BOX, ACCENT), &"─".repeat(w - 2));
            line.push(&format!("{}{}", BG_BOX, ACCENT), "┘");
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

fn put_row(rows: &mut [String], index: usize, line: Line) {
    if let Some(slot) = rows.get_mut(index) {
        *slot = line.finish("");
    }
}

pub(super) fn place(buf: &mut String, row: usize, col: usize, line: &str) {
    buf.push_str("\x1b[");
    push_num(buf, row);
    buf.push(';');
    push_num(buf, col);
    buf.push('H');
    buf.push_str(line);
}

/// Decimal formatting without a `format!` temporary. Row and column numbers
/// are per-cell hot in `paint`, and `write!` would show up in a profile.
fn push_num(buf: &mut String, mut n: usize) {
    let mut digits = [0u8; 20];
    let mut len = 0;
    loop {
        digits[len] = b'0' + (n % 10) as u8;
        len += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for i in (0..len).rev() {
        buf.push(digits[i] as char);
    }
}
/// Columns a worker's name starts at on the first list row: the margin, the
/// selection bar, one three-column guide per ancestor, one elbow when nested,
/// then the status dot and the space after it.
fn name_indent(depth: usize, selected: bool) -> usize {
    1 + selected as usize + 3 * depth + if depth > 0 { 3 } else { 0 } + 2
}

/// The list pane. Fills exactly `height` rows so the composed frame always
/// covers the previous one, and never leaves a stale line behind.
fn draw_agents(
    rows: &mut [String],
    app: &App,
    width: usize,
    height: usize,
    shown: Option<&[usize]>,
) {
    draw_agents_inner(rows, app, width, height, shown);
    blank_unwritten(rows, width);
}

fn draw_agents_inner(
    rows: &mut [String],
    app: &App,
    width: usize,
    height: usize,
    shown: Option<&[usize]>,
) {
    if rows.is_empty() {
        return;
    }
    let total = app.workers.len();
    let shown_len = shown.map_or(total, <[usize]>::len);
    draw_agents_title(rows, app, width, shown, total);

    // The prompt bar owns the last row of the pane while it is open.
    let prompt_row = app.filtering.then_some(height.saturating_sub(1));
    let list_height = if app.filtering {
        height.saturating_sub(1)
    } else {
        height
    };
    let visible = list_height.saturating_sub(2).max(1);
    if app.workers.is_empty() {
        draw_agents_note(rows, width, "  press n to start a worker session");
        return;
    }
    if shown_len == 0 {
        draw_agents_note(rows, width, "  no workers match — esc clears the filter");
        return;
    }
    let shown_pos = shown.map(|s| {
        s.iter()
            .position(|&i| i == app.selected.min(total.saturating_sub(1)))
            .unwrap_or(0)
    });
    let selected_pos = shown_pos.unwrap_or(app.selected);
    let start = selected_pos
        .saturating_sub(visible / 2)
        .min(shown_len.saturating_sub(visible));
    // Only the rows the list can actually draw need a `TreeRow` (each carries
    // a heap `Vec<bool>` of guides): building one per worker for all N was the
    // 1000-worker cost. The O(n) ancestry pass still runs over everyone, but
    // the per-row allocation is bounded by the visible window.
    let end = start.saturating_add(list_height).min(shown_len);
    let tree = match shown {
        Some(s) => tree_rows_filtered(&app.workers, s, start, end),
        None => tree_rows(&app.workers, start, end),
    };
    let tree = &tree;
    // Map a row offset in the pane to its worker index.
    let at = |pos: usize| -> usize {
        match shown {
            Some(s) => s.get(pos).copied().unwrap_or(*s.last().unwrap_or(&0)),
            None => pos,
        }
    };
    let selected = app.selected.min(total.saturating_sub(1));
    let mut row = 1;
    let mut pos = start;
    while pos < shown_len {
        if row >= list_height {
            break;
        }
        let counter_row = shown_len > visible && height >= 2 && !app.filtering;
        let last_row = if counter_row {
            list_height - 1
        } else {
            list_height
        };
        if row >= last_row {
            break;
        }
        let i = at(pos);
        row = draw_agents_row(
            rows,
            row,
            last_row,
            app,
            AgentRow {
                agent: &app.workers[i],
                info: tree.get(pos - start),
                selected: i == selected,
            },
            width,
        );
        pos += 1;
    }
    if shown_len > visible && height >= 2 && !app.filtering {
        let counter = format!("{}/{}", selected_pos + 1, shown_len);
        let mut line = Line::new(width);
        line.spaces(width.saturating_sub(display_width(&counter) + 1));
        line.push(FAINT, &counter);
        line.push("", " ");
        put_row(rows, list_height - 1, line);
    }
    if let Some(prompt_row) = prompt_row {
        let mut line = Line::new(width);
        line.push(ACCENT, "  / ");
        line.append(field_line(&app.filter, width.saturating_sub(6), true, ""));
        put_row(rows, prompt_row, line);
    }
}

/// The title row: what the pane holds, how many objectives it spans, and the
/// active filter with its match count.
fn draw_agents_title(
    rows: &mut [String],
    app: &App,
    width: usize,
    shown: Option<&[usize]>,
    total: usize,
) {
    let mut title = Line::new(width);
    title.push(BOLD, "WORKERS");
    if !app.workers.is_empty() {
        title.push(FAINT, &format!("  {}", app.workers.len()));
    }
    let teams: std::collections::HashSet<&str> = app
        .workers
        .iter()
        .map(|w| &*w.objective)
        .filter(|name| !name.is_empty())
        .collect();
    if !teams.is_empty() {
        title.push(FAINT, &format!("  ·  {}", teams.len()));
        title.push(
            FAINT,
            if teams.len() == 1 {
                " objective"
            } else {
                " objectives"
            },
        );
    }
    // The active-filter cue: what is typed and how many rows still match.
    if let Some(shown) = shown {
        title.push(ACCENT, "  filter ");
        title.push_data(ACCENT, &format!("\"{}\"", app.filter.text));
        title.push(FAINT, &format!("  {}/{}", shown.len(), total));
    }
    put_row(rows, 0, title);
}

/// The single hint line that stands in for the rows when there is nothing to
/// list: no worker at all, or none matching the filter.
fn draw_agents_note(rows: &mut [String], width: usize, note: &str) {
    let mut line = Line::new(width);
    line.push(MUTED, note);
    put_row(rows, 2, line);
}

/// One row's subject: the record, its place in the tree, and whether it is the
/// selected row. Bundled so the row drawer stays within the argument limit.
struct AgentRow<'a> {
    agent: &'a Worker,
    info: Option<&'a TreeRow>,
    selected: bool,
}

/// One worker's row, plus the task line under it while it is selected. Returns
/// the next free row of the pane, so the caller only advances `pos`.
fn draw_agents_row(
    rows: &mut [String],
    row: usize,
    last_row: usize,
    app: &App,
    entry: AgentRow<'_>,
    width: usize,
) -> usize {
    let AgentRow {
        agent,
        info,
        selected: is_sel,
    } = entry;
    let bg = if is_sel { SEL_BG } else { "" };
    let status = agent.status_label();
    let (dot, color) = status_style(status);
    // An unknown status comes straight from the record, so it can carry a
    // tab or a newline that `push_data` will render as spaces; measure the
    // text it will actually draw.
    let status = crate::util::sanitize_terminal_text(status);
    // The age is when the worker was created. `updated` moves on every status
    // write, so using it here made the column jump back to "now" each time an
    // agent reported anything.
    // `push_data` sanitizes on the way to the row, but the columns are
    // reserved from the raw text: a tab or newline in a record would
    // reserve nothing and then render as spaces.
    // A wedged harness keeps `status: "running"`, so the row says so: the
    // dot is the status, this suffix is the liveness mx derived from the
    // pane. Without it a 404 loop and a working worker look identical.
    let health = match &agent.health {
        crate::worker::Health::Stalled => " · stalled",
        crate::worker::Health::Error(_) => " · error",
        // The status word already reads `waiting` for an idle worker; this
        // suffix says the wait is derived from inactivity, not reported.
        _ if agent.idle && &*agent.status == "running" => " · idle",
        _ => "",
    };
    let right = format!(
        "{} · {}{}",
        crate::util::sanitize_terminal_text(&agent.harness),
        human_age(agent.created),
        health
    );
    let mut line = Line::new(width);
    line.push(bg, " ");
    if is_sel {
        line.push(&format!("{}{}", bg, ACCENT), "▌");
    }
    // One guide column per ancestor level, then a single elbow for this
    // row. U+2502/U+2514 render cleanly even in narrow panes.
    let depth = info.map(|r| r.depth).unwrap_or(0);
    if depth > 0 {
        let faint_bg = format!("{}{}", bg, FAINT);
        for continues in info.map(|r| r.guides.iter()).unwrap_or_default() {
            line.push(&faint_bg, if *continues { "│  " } else { "   " });
        }
        let is_last = info.map(|r| r.is_last).unwrap_or(true);
        line.push(&faint_bg, if is_last { "└─ " } else { "├─ " });
    }
    line.push(color, dot);
    line.push(bg, " ");
    let right_w = display_width(&right);
    // Unread channels: one marker and the line count, drawn just before
    // the right column. It is a subtraction between two maps the refresh
    // thread filled, so building a row never touches the filesystem.
    let unread = unread_for(app, &agent.name);
    // Past four digits the exact figure stops being readable at a glance and
    // starts eating the name's room, so cap the display; the count itself
    // stays exact for the tests.
    let badge = match unread {
        0 => String::new(),
        1..=9999 => format!("•{}", unread),
        _ => "•9999+".to_string(),
    };
    let badge_w = if badge.is_empty() {
        0
    } else {
        display_width(&badge) + 1
    };
    // Reserve the right column, the badge, their separating spaces and the
    // status word before the name, so a long name can never push any of
    // them off the row.
    let status_w = display_width(&status) + 1;
    let room = width.saturating_sub(line.used + right_w + 3 + badge_w + status_w);
    let mut name = Line::new(room);
    name.push_data(
        &format!("{}{}", bg, if is_sel { BOLD } else { "" }),
        &agent.name,
    );
    line.append(name);
    // Show the status word, not just the dot, so a stuck or failed worker
    // is legible even without colour; error and exited rows use the
    // existing attribute constants — no new palette. It gets its own
    // budget: the name shrinks to nothing before this word is cut.
    let mut state = Line::new(status_w);
    state.push_data(&format!("{}{}", bg, color), &format!(" {}", status));
    line.append(state);
    if !badge.is_empty() {
        line.push(bg, " ");
        line.push_data(&format!("{}{}", bg, ACCENT), &badge);
    }
    line.spaces(width.saturating_sub(line.used + right_w + 2));
    line.push_data(&format!("{}{}", bg, FAINT), &right);
    line.push(bg, " ");
    put_row(rows, row, line);
    let mut next = row + 1;
    if is_sel && next < last_row {
        // The SELECTED row's sub-line carries the worker's latest structured
        // result when the refresh thread read one: a glyph, a clipped summary
        // and the first artifact pointer. Everything external goes through
        // `push_data2`, the same sanitising path the task line uses.
        let result = app.results.get(&*agent.name);
        let first = agent.task.lines().next().unwrap_or("");
        let mut line = Line::new(width);
        // Start the task under the name, not at a fixed three spaces:
        // margin, selection bar, one guide column per ancestor, the elbow,
        // when nested, then the dot and its trailing space.
        line.push(SEL_BG, &" ".repeat(name_indent(depth, is_sel)));
        match result {
            Some(head) => {
                let (glyph, glyph_style) = if head.ok {
                    ("\u{2713}", ACCENT)
                } else {
                    ("\u{2715}", "")
                };
                line.push2(SEL_BG, glyph_style, glyph);
                line.push(SEL_BG, " ");
                line.push_data2(SEL_BG, FAINT, &head.summary);
                if !head.artifact.is_empty() {
                    line.push(SEL_BG, " ");
                    line.push2(SEL_BG, FAINT, "\u{00b7} ");
                    line.push_data2(SEL_BG, FAINT, &head.artifact);
                }
            }
            None => line.push_data2(
                SEL_BG,
                FAINT,
                if first.trim().is_empty() {
                    "waiting for input"
                } else {
                    first
                },
            ),
        }
        put_row(rows, next, line);
        next += 1;
    }
    next
}

/// Ancestry for every worker, in one pass. The previous version re-scanned the
/// whole list for each ancestor and each sibling, which made a 1000-worker
/// dashboard spend 128 ms per frame; this is O(n) and shares no data.
fn tree_rows(
    workers: &[crate::registry::Worker],
    start: usize,
    end: usize,
) -> Vec<TreeRow> {
    use std::collections::HashMap;
    let index: HashMap<&str, usize> = workers
        .iter()
        .enumerate()
        .map(|(i, w)| (&*w.name, i))
        .collect();
    // `is_last` is about siblings, and the registry keeps children right after
    // their parent, so the last worker seen for a parent is the last child.
    let mut last_child = vec![true; workers.len()];
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for i in (0..workers.len()).rev() {
        let parent = &*workers[i].parent;
        if parent.is_empty() {
            continue;
        }
        if seen.insert(parent, i).is_some() {
            last_child[i] = false;
        }
    }
    // Build a row only for the visible window `[start, end)`; the ancestry and
    // sibling passes above are still O(n) but allocate no per-row `Vec<bool>`.
    (start..end)
        .map(|i| {
            let worker = &workers[i];
            let mut chain: Vec<usize> = Vec::new();
            let mut current = worker;
            let mut guard = 0;
            while !current.parent.is_empty() && guard < 32 {
                let Some(&parent) = index.get(&*current.parent) else {
                    break;
                };
                chain.push(parent);
                current = &workers[parent];
                guard += 1;
            }
            chain.reverse();
            let guides = chain.iter().map(|&idx| !last_child[idx]).collect();
            TreeRow {
                depth: chain.len(),
                guides,
                is_last: last_child[i],
            }
        })
        .collect()
}

fn draw_new_form(frame: &mut Frame, app: &App, form: &NewAgentForm, width: usize, height: usize) {
    let fw = frame.width();
    // The form has rows for the model and mx tools fields; below this the
    // info line and the error line would overlap the border.
    if width < FORM_MIN_SIZE.0 || height < FORM_MIN_SIZE.1 {
        let room = width.saturating_sub(4);
        let mut line = Line::new(room);
        line.push(
            &format!("{}{}", BG_DIM, YELLOW),
            &format!(
                "terminal too small for the new-worker form (need {}x{})",
                FORM_MIN_SIZE.0, FORM_MIN_SIZE.1
            ),
        );
        set_overlay_row(frame.rows_mut(), height / 2 - 1, fw, 3, room, line, BG_DIM);
        let mut hint = Line::new(room);
        hint.push(&format!("{}{}", BG_DIM, FAINT), "esc cancel");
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

    let pickable = app.cfg.pickable_harnesses();
    let Some(harness) = pickable.get(form.harness_idx) else {
        let mut line = Line::new(inner);
        line.push(RED, "No harness is configured.");
        stamp(frame, y, line);
        let mut hint = Line::new(inner);
        hint.push(FAINT, "esc close   edit .mx/config.toml");
        stamp(frame, y + h - 3, hint);
        return;
    };

    let mut header = Line::new(inner);
    header.push(ACCENT, "+");
    header.push(BOLD, " new worker");
    header.push(MUTED, "   isolated harness session");
    stamp(frame, y, header);

    let labels = ["name", "harness", "model", "task", "mx tools"];
    for (idx, label) in labels.iter().enumerate() {
        let fy = y + 3 + idx * 2;
        let focused = form.focus == idx;
        let mut row = Line::new(inner);
        row.push(if focused { ACCENT } else { MUTED }, label);
        row.spaces(10usize.saturating_sub(label.chars().count()));
        let field = inner.saturating_sub(10);
        match idx {
            0 => row.append(field_line(&form.name, field, focused, "reviewer")),
            1 => {
                let mut value = Line::new(field);
                value.push(FG, &harness.label);
                value.push(FAINT, &format!("  ({})", harness.command));
                row.append(value);
            }
            2 => {
                let placeholder = if harness.model_args.is_empty() {
                    "harness default (no model_args)"
                } else {
                    "harness default"
                };
                row.append(field_line(&form.model, field, focused, placeholder));
            }
            3 => row.append(field_line(
                &form.task,
                field,
                focused,
                "what should it work on?",
            )),
            _ => row.append(field_line(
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
            line.push(color, "◀▶");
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
        line.push(FAINT, &part);
        stamp(frame, y + 15 + offset, line);
    }

    if let Some(err) = &form.error {
        let mut line = Line::new(inner);
        line.push(RED, err);
        stamp(frame, y + 17, line);
    }

    let mut actions = Line::new(inner);
    actions.push(
        FAINT,
        "tab next   shift-tab back   enter create   esc cancel",
    );
    stamp(frame, y + h - 3, actions);
}

/// One input field, scrolled by columns so a wide glyph never pushes the
/// cursor off the field.
fn field_line(field: &Field, width: usize, focused: bool, placeholder: &str) -> Line {
    let mut line = Line::new(width);
    if field.text.is_empty() && !focused {
        line.push(FAINT, placeholder);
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
        line.push(FG, &before);
        line.push("\x1b[7m", &cur);
        line.push("\x1b[27m", &rest);
    } else {
        line.push(FG, &format!("{}{}{}", before, cur, rest));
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
    confirm: Confirm,
) {
    let fw = frame.width();
    let w = confirm.max_width.min(width.saturating_sub(6)).max(30);
    let h = 9;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    match confirm.verb_style {
        Some(style) => {
            title.push(style, confirm.title);
            title.push(BOLD, name);
            title.push(style, "?");
        }
        None => title.push(BOLD, &format!("{}{}?", confirm.title, name)),
    }
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    if confirm.wrap_body {
        for (offset, part) in wrap(confirm.body, iw).iter().take(2).enumerate() {
            let mut body = Line::new(iw);
            body.push(MUTED, part);
            set_box_row(frame.rows_mut(), y + 3 + offset, fw, x, w, body);
        }
    } else {
        let mut body = Line::new(iw);
        body.push(MUTED, confirm.body);
        set_box_row(frame.rows_mut(), y + 3, fw, x, w, body);
    }
    let mut actions = Line::new(iw);
    actions.push(confirm.key_style, "y");
    actions.push(MUTED, &format!(" {}   ", confirm.action));
    actions.push(FG, "esc");
    actions.push(MUTED, " cancel");
    set_box_row(frame.rows_mut(), y + h - 4, fw, x, w, actions);
}

fn draw_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
    draw_confirm_dialog(
        frame,
        name,
        width,
        height,
        Confirm {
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

fn draw_restart_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
    draw_confirm_dialog(
        frame,
        name,
        width,
        height,
        Confirm {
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

fn draw_delete_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
    draw_confirm_dialog(
        frame,
        name,
        width,
        height,
        Confirm {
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
fn draw_log(frame: &mut Frame, app: &App, width: usize, height: usize) {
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
    title.push(BOLD, "mx.log");
    let note = log_note(available, scroll, app.log.len());
    if !note.is_empty() {
        let room = iw.saturating_sub(title.used + display_width(&note) + 1);
        title.spaces(room);
        title.push(FAINT, &note);
    }
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);

    if app.log.is_empty() {
        let mut hint = Line::new(iw);
        hint.push(MUTED, "Nothing logged yet.");
        set_box_row(frame.rows_mut(), y + 2, fw, x, w, hint);
        // The action row owns the last interior row, so the second hint only
        // fits while the box is taller than its minimum.
        if h > 6 {
            let mut hint = Line::new(iw);
            hint.push(
                FAINT,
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
            line.push_data(FG, text);
            set_box_row(frame.rows_mut(), y + 2 + offset, fw, x, w, line);
        }
    }

    let mut actions = Line::new(iw);
    actions.push(FAINT, "L");
    actions.push(MUTED, " or ");
    actions.push(FAINT, "esc");
    actions.push(MUTED, " close   ");
    actions.push(FAINT, "pgup/pgdn");
    actions.push(MUTED, " scroll");
    set_box_row(frame.rows_mut(), y + h - 3, fw, x, w, actions);
}

/// Columns the side panel takes from the list, 0 when there is no room for one.
///
/// The list keeps the 48 columns the layout needs, so a narrow terminal shows
/// the panels through the `p` overlay instead of squeezing the worker rows.
fn panel_column_width(app: &App, width: usize) -> usize {
    if app.panels.is_empty() || width < 48 + PANEL_MIN_WIDTH {
        return 0;
    }
    (width / 3).clamp(PANEL_MIN_WIDTH, PANEL_MAX_WIDTH)
}

/// One row of the side panel: a panel title, one of its lines, its error, or a
/// blank separator. `finish` pads it to exactly `w` columns.
fn panel_cell(app: &App, row: usize, w: usize) -> Line {
    let mut line = Line::new(w);
    let mut index = 0;
    for panel in &app.panels {
        if index == row {
            line.push_data2(BOLD, ACCENT, &panel.title);
            return line;
        }
        index += 1;
        for text in &panel.lines {
            if index == row {
                line.push_data(FG, text);
                return line;
            }
            index += 1;
        }
        if let Some(error) = &panel.error {
            if index == row {
                line.push_data(RED, error);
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
fn draw_panels(frame: &mut Frame, app: &App, width: usize, height: usize) {
    let fw = frame.width();
    let footer_row = height - 1;
    let w = width.saturating_sub(4).clamp(20, width);
    let h = footer_row.saturating_sub(2).max(3).min(height);
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = 2;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(BOLD, "panels");
    set_box_row(frame.rows_mut(), y, fw, x, w, title);
    // The action row owns the last interior row, so the panels share the rest.
    let limit = y + h - 3;
    let mut row = y + 1;
    for panel in &app.panels {
        if row >= limit {
            break;
        }
        let mut line = Line::new(iw);
        line.push_data2(BOLD, ACCENT, &panel.title);
        set_box_row(frame.rows_mut(), row, fw, x, w, line);
        row += 1;
        for text in &panel.lines {
            if row >= limit {
                break;
            }
            let mut line = Line::new(iw);
            line.push_data(FG, text);
            set_box_row(frame.rows_mut(), row, fw, x, w, line);
            row += 1;
        }
        if let Some(error) = &panel.error {
            if row >= limit {
                break;
            }
            let mut line = Line::new(iw);
            line.push_data(RED, error);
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
        hint.push(MUTED, "no panel plugin is enabled");
        set_box_row(frame.rows_mut(), row, fw, x, w, hint);
    }
    if h >= 5 {
        let mut actions = Line::new(iw);
        actions.push(FAINT, "p");
        actions.push(MUTED, " or ");
        actions.push(FAINT, "esc");
        actions.push(MUTED, " close");
        set_box_row(frame.rows_mut(), y + h - 3, fw, x, w, actions);
    }
}

/// The `?` overlay: every browse key in one box, dismissible with `?`, `esc`
/// or `q` — never quitting. The box is clamped to the frame so a short
/// terminal still shows the top of the list rather than indexing past it.
fn draw_help(frame: &mut Frame, width: usize, height: usize) {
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
    title.push(BOLD, "keys");
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    for (offset, (key, meaning)) in rows.iter().enumerate() {
        if y + 2 + offset >= y + h - 3 {
            break;
        }
        let mut line = Line::new(iw);
        line.push(ACCENT, key);
        line.push(MUTED, "  ");
        line.push(FG, meaning);
        set_box_row(frame.rows_mut(), y + 2 + offset, fw, x, w, line);
    }
    let mut actions = Line::new(iw);
    actions.push(FAINT, "?");
    actions.push(MUTED, " close   ");
    actions.push(FAINT, "esc");
    actions.push(MUTED, " close");
    if h >= 5 {
        set_box_row(frame.rows_mut(), y + h - 3, fw, x, w, actions);
    }
}

fn status_style(status: &str) -> (&'static str, &'static str) {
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

pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    if width == 0 {
        return out;
    }
    for raw in text.lines() {
        let expanded = raw.replace('\t', "    ");
        if expanded.trim_end().is_empty() {
            out.push(String::new());
            continue;
        }
        // Preserve indentation: tasks often contain code blocks and lists.
        // Measure in characters, not bytes: a U+3000 or a no-break space is
        // several bytes but one character, and slicing by the byte offset
        // swallowed the first words of the line.
        let trimmed = expanded.trim_start();
        let indent_len = expanded.chars().count() - trimmed.chars().count();
        let indent: String = expanded
            .chars()
            .take(indent_len.min(width.saturating_sub(1)))
            .collect();
        let indent_w = display_width(&indent);
        let body = trimmed.trim_end();
        let mut line = indent.clone();
        let mut used = indent_w;
        for word in body.split_whitespace() {
            let w = display_width(word);
            if used > indent_w && used + 1 + w > width {
                out.push(std::mem::take(&mut line));
                line.push_str(&indent);
                used = indent_w;
            }
            if used > indent_w {
                line.push(' ');
                used += 1;
            }
            if w > width.saturating_sub(indent_w).max(1) {
                // Break very long tokens on rendered-cluster boundaries, so a
                // variation selector, a ZWJ join or a flag pair is never split
                // across rows - a split cluster draws columns its code points
                // do not predict, which overflows the row.
                let mut rest = word;
                while !rest.is_empty() {
                    let budget = width.saturating_sub(used).max(1);
                    let mut cut = crate::util::boundary_at(rest, budget);
                    if cut == 0 {
                        if used > indent_w {
                            out.push(std::mem::take(&mut line));
                            line.push_str(&indent);
                            used = indent_w;
                            continue;
                        }
                        // A single cluster wider than the whole row: keep it
                        // intact and let the row clip it.
                        cut = crate::util::cluster_len(rest);
                    }
                    line.push_str(&rest[..cut]);
                    used += display_width(&rest[..cut]);
                    rest = &rest[cut..];
                    if !rest.is_empty() {
                        out.push(std::mem::take(&mut line));
                        line.push_str(&indent);
                        used = indent_w;
                    }
                }
            } else {
                line.push_str(word);
                used += w;
            }
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multibyte_indent_keeps_every_word() {
        // U+3000 is three bytes and one character: measuring the indent in
        // bytes made `wrap` treat the first two characters of the body as
        // indentation and glue the words together.
        assert_eq!(wrap("\u{3000}ab cd", 40), vec!["\u{3000}ab cd".to_string()]);
    }

    #[test]
    fn an_ascii_indent_is_preserved() {
        assert_eq!(wrap("    one two", 40), vec!["    one two".to_string()]);
    }

    #[test]
    fn a_long_indent_does_not_hide_the_body() {
        // A body token wider than the room left after the indent is split
        // across rows, but no character may go missing.
        let wrapped = wrap("        deep", 6);
        let joined: String = wrapped
            .join("")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(joined.ends_with("deep"), "{wrapped:?}");
    }
}
