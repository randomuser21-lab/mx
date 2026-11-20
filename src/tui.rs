use std::collections::{HashMap, HashSet};

use crate::config::Config;
use crate::registry::Worker;
use crate::term::Key;
use crate::util::{display_width, human_age, shorten_path};
const FG: &str = "\x1b[38;5;252m";
const MUTED: &str = "\x1b[38;5;244m";
const FAINT: &str = "\x1b[38;5;240m";
const ACCENT: &str = "\x1b[38;5;81m";
const GREEN: &str = "\x1b[38;5;114m";
const YELLOW: &str = "\x1b[38;5;221m";
const RED: &str = "\x1b[38;5;203m";
const BLUE: &str = "\x1b[38;5;111m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";
const SEL_BG: &str = "\x1b[48;5;237m";
const BG_BAR: &str = "\x1b[48;5;235m";
const BG_BOX: &str = "\x1b[48;5;236m";
const BG_TOAST: &str = "\x1b[48;5;238m";
const BG_DIM: &str = "\x1b[48;5;234m";

pub enum Screen {
    Browse,
    New(NewAgentForm),
    ConfirmRestart(String),
    ConfirmKill(String),
    ConfirmDelete(String),
    /// The `?` key map. An overlay that owns the screen, like the confirms.
    Help,
    /// The project's `mx.log`, read once when it opened. Scrolls like the
    /// preview: the box is a window on text that is already in memory, so
    /// nothing stats or tails the file while the overlay is up.
    Log,
}

pub struct App {
    pub root: std::path::PathBuf,
    pub cfg: Config,
    pub workers: Vec<Worker>,
    pub selected: usize,
    pub screen: Screen,
    pub preview: String,
    /// How far back from the tail of `preview` the pane is parked, in lines.
    /// Zero means "follow": the newest capture line sits on the last row.
    /// Measured from the tail rather than from the top because a capture is
    /// always a tail window of the session — the same distance therefore keeps
    /// the same text under a parked view when new output arrives.
    pub preview_scroll: usize,
    pub preview_for: String,
    /// `window_activity` of the pane the preview was captured from, so an
    /// unchanged value lets the dashboard skip the capture.
    pub preview_activity: Option<u64>,
    pub toast: Option<(String, u64)>,
    pub orchestrator: String,
    pub quit: bool,
    /// Last rendered terminal size, so key handling can refuse actions on a
    /// screen that is currently not visible.
    pub size: (usize, usize),
    /// The live list filter, shared by the `/` prompt and the applied state.
    pub filter: Field,
    /// True while the `/` prompt is open and keystrokes edit `filter`.
    pub filtering: bool,
    /// The log overlay's text, sanitized when it was loaded. Empty whenever
    /// the overlay is closed, so a dismissal frees it.
    pub log: Vec<String>,
    /// How far back from the tail of `log` the overlay is parked, in lines.
    /// Same tail-relative convention as `preview_scroll`.
    pub log_scroll: usize,
    /// Absolute line count of each worker's channels, as the refresh thread
    /// last measured them. Filled by the loop, never by `compose`.
    pub feed: HashMap<String, u64>,
    /// The count the dashboard has already shown for each worker: opening a
    /// worker in the preview raises it to `feed`, which clears the badge.
    pub seen: HashMap<String, u64>,
}

pub struct Field {
    pub text: String,
    pub cursor: usize,
}

impl Field {
    pub fn new(text: &str) -> Self {
        Field {
            text: text.to_string(),
            cursor: text.chars().count(),
        }
    }

    fn insert(&mut self, ch: char) {
        let idx = self.byte_index(self.cursor);
        self.text.insert(idx, ch);
        self.cursor += 1;
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index(self.cursor - 1);
        let end = self.byte_index(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
    }

    fn delete(&mut self) {
        if self.cursor >= self.text.chars().count() {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    fn byte_index(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }

    fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.chars().count());
    }

    fn home(&mut self) {
        self.cursor = 0;
    }

    fn end(&mut self) {
        self.cursor = self.text.chars().count();
    }

    fn clear_line(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    fn kill_word(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        let start = self.byte_index(i);
        let end = self.byte_index(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor = i;
    }
}

pub struct NewAgentForm {
    pub name: Field,
    pub task: Field,
    pub harness_idx: usize,
    /// Index into `app.cfg.sandboxes`; 0 is "none" and the profiles follow.
    pub sandbox_idx: usize,
    pub mx_tools: Field,
    pub focus: usize,
    pub error: Option<String>,
}

impl NewAgentForm {
    pub fn new(cfg: &Config) -> Self {
        NewAgentForm {
            name: Field::new(""),
            task: Field::new(""),
            harness_idx: cfg.harness_index(&cfg.general.default_harness),
            sandbox_idx: cfg
                .sandboxes
                .iter()
                .position(|s| s.name == cfg.general.default_sandbox)
                .map(|i| i + 1)
                .unwrap_or(0),
            mx_tools: Field::new(""),
            focus: 0,
            error: None,
        }
    }
}

/// One answer from the background refresh: the worker list as the registry
/// sees it now, plus any transport warning worth showing as a toast.
pub struct Refresh {
    pub workers: Vec<Worker>,
    pub warning: Option<String>,
    /// Channel line counts, measured by the refresh thread's `feed::Counter`.
    pub feed: Vec<crate::feed::Feed>,
}

pub fn screen_id(app: &App) -> u8 {
    match app.screen {
        Screen::Browse => {
            // The filter prompt is an overlay too: the loop must clear once
            // when it opens or closes, but typing inside it only changes the
            // bar row, which the frame diff already handles. An applied
            // filter also reflows the list, so it gets its own id.
            if app.filtering {
                6
            } else if !app.filter.text.is_empty() {
                7
            } else {
                0
            }
        }
        Screen::New(_) => 1,
        Screen::ConfirmKill(_) => 2,
        Screen::ConfirmDelete(_) => 3,
        Screen::ConfirmRestart(_) => 4,
        Screen::Help => 5,
        // The log overlay owns the screen like the help box, so the loop has
        // to clear on open and on close instead of diffing across both.
        Screen::Log => 8,
    }
}

/// Unread lines for one worker: what its channels hold beyond the figure the
/// dashboard has already shown. Zero when nothing arrived since the last look.
pub fn unread_for(app: &App, name: &str) -> u64 {
    let feed = app.feed.get(name).copied().unwrap_or(0);
    let seen = app.seen.get(name).copied().unwrap_or(0);
    feed.saturating_sub(seen)
}

/// Absorb one refresh pass.
///
/// A worker starts at zero read lines, not at its current count: the dashboard
/// has displayed nothing yet, so everything its channels hold is unread — that
/// is the point of the badge, since an orchestrator opens the dashboard to find
/// out which child spoke while it was away. A worker that vanished from the
/// registry loses its figures instead of leaving them behind forever.
pub fn absorb_feed(app: &mut App, feed: &[crate::feed::Feed]) {
    // The map is updated in place: a pass over an unchanged registry keeps the
    // name allocations it already holds, where rebuilding it cloned a name per
    // worker every two seconds. The key sets are equal exactly when the lengths
    // match and every arriving name is already known, which is the case that
    // costs nothing to check; only a registry that gained or lost a record pays
    // the sweep.
    let unchanged = app.feed.len() == feed.len()
        && feed.iter().all(|entry| app.feed.contains_key(&entry.name));
    if !unchanged {
        let live: HashSet<&str> = feed.iter().map(|entry| entry.name.as_str()).collect();
        app.feed.retain(|name, _| live.contains(name.as_str()));
        app.seen.retain(|name, _| live.contains(name.as_str()));
    }
    for entry in feed {
        match app.feed.get_mut(&entry.name) {
            Some(lines) => *lines = entry.lines,
            None => {
                app.feed.insert(entry.name.clone(), entry.lines);
            }
        }
    }
}

/// The preview is showing this worker: everything it has written so far is now
/// read, so its badge clears, the way an opened inbox stops being unread.
pub fn mark_viewed(app: &mut App, name: &str) {
    if let Some(lines) = app.feed.get(name).copied() {
        app.seen.insert(name.to_string(), lines);
    }
}

/// One composed screen. `rows[row]` holds the styled text of a whole terminal
/// row, already padded to the frame width and free of newlines. Composing whole
/// rows, instead of emitting an absolute cursor move for every cell, is what
/// lets the dashboard write only the lines that actually changed.
pub struct Frame {
    width: usize,
    height: usize,
    rows: Vec<String>,
}

impl Frame {
    /// Every composed row, top to bottom. The dashboard only ever needs the
    /// diff, so this exists for the frame-level tests.
    #[cfg(test)]
    pub fn rows(&self) -> &[String] {
        &self.rows
    }

    pub fn new(width: usize, height: usize) -> Frame {
        Frame {
            width,
            height,
            rows: vec![String::new(); height],
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn row(&self, row: usize) -> &str {
        self.rows.get(row).map(String::as_str).unwrap_or("")
    }

    /// Row storage for the overlay painters, which stamp whole rows.
    pub fn rows_mut(&mut self) -> &mut [String] {
        &mut self.rows
    }

    fn put(&mut self, row: usize, text: String) {
        if row < self.height {
            self.rows[row] = text;
        }
    }

    /// Compose one body row from its two panes: the list, a faint rule, the
    /// preview. Each half is already padded to its own width, so the row comes
    /// out exactly `width` columns wide.
    fn put_panes(&mut self, row: usize, left: String, right: String) {
        let mut text = left;
        text.push_str(FAINT);
        text.push_str("│ ");
        text.push_str(RESET);
        text.push_str(&right);
        self.put(row, text);
    }
}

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
        // both panes always fit and there is no short-body path to blank.
        // 46% of the screen, but a name column wider than this just pushes the
        // harness and age to the far right of an empty row: cap it and give the
        // preview the room instead.
        let list_width = (width * 46 / 100).clamp(34, 56).min(width.saturating_sub(30));
        let preview_width = width - list_width - 2;
        let mut left = vec![String::new(); body_height];
        let mut right = vec![String::new(); body_height];
        // One shown set per frame: the pane-level filter arithmetic needs it
        // twice, so it is computed here once and handed to both panes.
        let shown = shown_indices(app);
        draw_agents(&mut left, app, &shown, list_width, body_height);
        draw_preview(&mut right, app, &shown, preview_width, body_height);
        for (offset, (l, r)) in left.into_iter().zip(right).enumerate() {
            frame.put_panes(body_top + offset, l, r);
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
    left.push_data(MUTED, &shorten_path(&app.root.display().to_string(), width / 3));
    let right = if app.orchestrator.is_empty() {
        format!("workers {}", app.workers.len())
    } else {
        format!("orchestrator {}", app.orchestrator)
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

fn footer_keys(app: &App, width: usize) -> &'static str {
    // Scrolling only means something when the capture is longer than the pane,
    // so the bar gains its scroll keys exactly then: a key bar that lists keys
    // which do nothing is how a footer stops being trusted.
    let scrollable = matches!(app.screen, Screen::Browse) && preview_scrollable(app);
    let full = match &app.screen {
        Screen::Browse if app.filtering => "enter apply  esc clear cancel",
        Screen::Browse if scrollable => {
            "pgup/pgdn scroll  home/end oldest/newest  j/k move  enter jump  / filter  ? help  q quit"
        }
        Screen::Browse => {
            "j/k move  enter jump  / filter  ? help  n new  r restart  d done  p pause  x kill  X delete  q quit"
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
    };
    if display_width(full) + 2 <= width {
        return full;
    }
    match &app.screen {
        Screen::Browse if scrollable && width >= 40 => "j/k  pgup/pgdn  enter  q",
        Screen::Browse if width >= 40 => "j/k  enter  n  x  X  q",
        Screen::Browse if width >= 24 => "j/k  enter  n  q",
        Screen::Browse => "j/k n q",
        Screen::New(_) if width >= 24 => "tab  enter  esc",
        Screen::New(_) => "enter esc",
        Screen::ConfirmRestart(_) | Screen::ConfirmKill(_) | Screen::ConfirmDelete(_) => "y  esc",
        Screen::Help => "?  esc",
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
        self.text.push_str(&" ".repeat(n));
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
            set_box_row(rows, y - 1 + offset, width, x, w, Line::new(w.saturating_sub(4)));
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

fn place(buf: &mut String, row: usize, col: usize, line: &str) {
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

/// The list pane. Fills exactly `height` rows so the composed frame always
/// covers the previous one, and never leaves a stale line behind.
fn draw_agents(rows: &mut [String], app: &App, shown: &Option<Vec<usize>>, width: usize, height: usize) {
    for row in rows.iter_mut() {
        *row = blank_row(width, "");
    }
    if rows.is_empty() {
        return;
    }
    // The shown set: the whole list when no filter is active, the matching
    // rows otherwise. Computed once per frame by `compose` and shared with
    // the preview pane.
    let total = app.workers.len();
    let shown_len = shown.as_ref().map_or(total, Vec::len);
    let mut title = Line::new(width);
    title.push(BOLD, "WORKERS");
    if !app.workers.is_empty() {
        title.push(FAINT, &format!("  {}", app.workers.len()));
    }
    // Objective count: a set gives the distinct count directly, instead of
    // sorting and dedupping the whole list every frame for a title figure.
    let teams: HashSet<&str> = app
        .workers
        .iter()
        .filter(|w| !w.objective.is_empty())
        .map(|w| &*w.objective)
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
    if let Some(shown) = &shown {
        title.push(ACCENT, "  filter ");
        title.push_data(ACCENT, &format!("\"{}\"", app.filter.text));
        title.push(FAINT, &format!("  {}/{}", shown.len(), total));
    }
    put_row(rows, 0, title);

    // The prompt bar owns the last row of the pane while it is open.
    let prompt_row = app.filtering.then_some(height.saturating_sub(1));
    let list_height = if app.filtering {
        height.saturating_sub(1)
    } else {
        height
    };
    let visible = list_height.saturating_sub(2).max(1);
    if app.workers.is_empty() {
        let mut line = Line::new(width);
        line.push(MUTED, "  press n to start a worker session");
        put_row(rows, 2, line);
        return;
    }
    if shown_len == 0 {
        let mut line = Line::new(width);
        line.push(MUTED, "  no workers match — esc clears the filter");
        put_row(rows, 2, line);
        return;
    }
    let shown_pos = shown.as_ref().map(|s| {
        s.iter()
            .position(|&i| i == app.selected.min(total.saturating_sub(1)))
            .unwrap_or(0)
    });
    let selected_pos = shown_pos.unwrap_or(app.selected);
    let tree = tree_rows(&app.workers, shown.as_deref());
    let tree = &tree;
    // Map a row offset in the pane to its worker index.
    let at = |pos: usize| -> usize {
        match &shown {
            Some(s) => s.get(pos).copied().unwrap_or(*s.last().unwrap_or(&0)),
            None => pos,
        }
    };
    let tree_at = |i: usize| -> Option<&TreeRow> {
        match &shown {
            Some(s) => s.iter().position(|&x| x == i).and_then(|p| tree.get(p)),
            None => tree.get(i),
        }
    };
    let start = selected_pos
        .saturating_sub(visible / 2)
        .min(shown_len.saturating_sub(visible));
    let selected = app.selected.min(total.saturating_sub(1));
    let mut row = 1;
    let mut pos = start;
    // Selected-row style pairs: every one of these used to be a format!
    // per drawn row; they are constant per frame, so build them once.
    // Unselected rows have an empty background, where the pair degenerates
    // to the bare foreground style.
    let sel_accent = format!("{}{}", SEL_BG, ACCENT);
    let sel_faint = format!("{}{}", SEL_BG, FAINT);
    let sel_bold = format!("{}{}", SEL_BG, BOLD);

    while pos < shown_len {
        if row >= list_height {
            break;
        }
        let counter_row = shown_len > visible && height >= 2 && !app.filtering;
        let last_row = if counter_row { list_height - 1 } else { list_height };
        if row >= last_row {
            break;
        }
        let i = at(pos);
        let agent = &app.workers[i];
        let is_sel = i == selected;
        let bg = if is_sel { SEL_BG } else { "" };
        let (dot, color) = status_style(agent.status_label());
        let right = format!("{} · {}", agent.harness, human_age(agent.updated));
        let mut line = Line::new(width);
        let info = tree_at(i);
        line.push(bg, " ");
        if is_sel {
            line.push(&sel_accent, "▌");
        }
        // One guide column per ancestor level, then a single elbow for this
        // row. U+2502/U+2514 render cleanly even in narrow panes.
        let depth = info.map(|r| r.depth).unwrap_or(0);
        if depth > 0 {
            let faint_bg: &str = if is_sel { &sel_faint } else { FAINT };
            for continues in info.map(|r| r.guides.iter()).unwrap_or_default() {
                line.push(faint_bg, if *continues { "│  " } else { "   " });
            }
            let is_last = info.map(|r| r.is_last).unwrap_or(true);
            line.push(faint_bg, if is_last { "└─ " } else { "├─ " });
        }
        line.push(color, dot);
        line.push(bg, " ");
        let right_w = display_width(&right);
        // Unread channels: one marker and the line count, drawn just before
        // the right column. It is a subtraction between two maps the refresh
        // thread filled, so building a row never touches the filesystem.
        let unread = unread_for(app, &agent.name);
        // Past four digits the exact figure stops being readable at a
        // glance and starts eating the name's room, so cap the display; the
        // count itself stays exact for the preview and the tests.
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
        // Reserve the right column, the badge and their separating spaces
        // before the name, so a long name can never push either off the row.
        let room = width.saturating_sub(line.used + right_w + 3 + badge_w);
        let mut name = Line::new(room);
        name.push_data(if is_sel { &sel_bold } else { "" }, &agent.name);
        // Show the status word, not just the dot, so a stuck or failed
        // worker is legible even without colour; error and exited rows use
        // the existing attribute constants — no new palette.
        let status_word = format!(" {}", agent.status_label());
        if is_sel {
            // The status word keeps its colour on the highlighted row; the
            // pair is built per row because the colour differs per status,
            // unlike the frame-constant pairs above.
            name.push_data(&format!("{}{}", SEL_BG, color), &status_word);
        } else {
            name.push_data(color, &status_word);
        }
        line.append(name);
        if !badge.is_empty() {
            line.push(bg, " ");
            line.push_data(if is_sel { &sel_accent } else { ACCENT }, &badge);
        }
        line.spaces(width.saturating_sub(line.used + right_w + 2));
        line.push_data(if is_sel { &sel_faint } else { FAINT }, &right);
        line.push(bg, " ");
        put_row(rows, row, line);
        row += 1;
        if is_sel && row < last_row {
            let first = agent.task.lines().next().unwrap_or("");
            let mut line = Line::new(width);
            line.push(SEL_BG, "   ");
            line.push_data(
                &sel_faint,
                if first.trim().is_empty() {
                    "waiting for input"
                } else {
                    first
                },
            );
            put_row(rows, row, line);
            row += 1;
        }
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

/// For each worker, the ancestor chain, whether it is the last child at each
/// level, and whether it is the last child of its own parent.
struct TreeRow {
    depth: usize,
    /// One bool per ancestor level: true when that ancestor still has a
    /// sibling after it, so its guide column must continue.
    guides: Vec<bool>,
    is_last: bool,
}

/// Ancestry for every worker, in one pass. The previous version re-scanned the
/// whole list for each ancestor and each sibling, which made a 1000-worker
/// dashboard spend 128 ms per frame; this is O(n) and shares no data.
fn tree_rows(workers: &[Worker], shown: Option<&[usize]>) -> Vec<TreeRow> {
    use std::collections::HashMap;
    // The rows walked below: the whole list unfiltered, the shown set when a
    // filter is active. Everything below works in row positions and goes
    // through `idx` only to reach the worker record, so both paths share one
    // index space.
    let idx = |row: usize| match shown {
        Some(s) => s[row],
        None => row,
    };
    let count = shown.map_or(workers.len(), <[usize]>::len);
    // An unfiltered lookup covers every worker; a filtered one covers only
    // the shown rows, so a row whose parent is hidden becomes root-level —
    // keeping the parent chain visible would fight the filter, and a broken
    // guide column reads worse than a shallower tree.
    let mut index: HashMap<&str, usize> = match shown {
        Some(s) => HashMap::with_capacity(s.len()),
        None => HashMap::with_capacity(workers.len()),
    };
    for row in 0..count {
        index.insert(&*workers[idx(row)].name, row);
    }
    // `is_last` is about siblings, and the registry keeps children right after
    // their parent, so the last worker seen for a parent is the last child.
    let mut last_child = vec![true; count];
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for row in (0..count).rev() {
        let parent = &*workers[idx(row)].parent;
        if parent.is_empty() {
            continue;
        }
        if seen.insert(parent, row).is_some() {
            last_child[row] = false;
        }
    }
    (0..count)
        .map(|row| {
            let worker = &workers[idx(row)];
            let mut chain: Vec<usize> = Vec::new();
            let mut current = worker;
            let mut guard = 0;
            while !current.parent.is_empty() && guard < 32 {
                let Some(&parent) = index.get(&*current.parent) else {
                    // The chain ends at the first hidden ancestor, which
                    // makes the row root-level in the filtered view.
                    break;
                };
                chain.push(parent);
                current = &workers[idx(parent)];
                guard += 1;
            }
            chain.reverse();
            let guides = chain.iter().map(|&row| !last_child[row]).collect();
            TreeRow {
                depth: chain.len(),
                guides,
                is_last: last_child[row],
            }
        })
        .collect()
}

/// Case-insensitive substring test over the fields a user would search by:
/// name, harness, status and task text. One allocation per field per call is
/// fine because this only runs while a filter is active — the unfiltered
/// 1000-worker path never pays for it. The needle arrives already
/// lowercased by the caller, so a frame's lookups pay for it once.
fn matches_filter(worker: &Worker, needle: &str) -> bool {
    [&*worker.name, &*worker.harness, &*worker.status, &*worker.task]
        .iter()
        .any(|field| field.to_lowercase().contains(needle))
}

/// Indices of the workers passing the filter, in list order. `None` when no
/// filter is active, so the common path allocates nothing.
fn shown_indices_with(app: &App, needle: &str) -> Option<Vec<usize>> {
    if app.filter.text.is_empty() {
        return None;
    }
    Some(
        app.workers
            .iter()
            .enumerate()
            .filter(|(_, w)| matches_filter(w, needle))
            .map(|(i, _)| i)
            .collect(),
    )
}

fn shown_indices(app: &App) -> Option<Vec<usize>> {
    shown_indices_with(app, &app.filter.text.to_lowercase())
}

/// Keep `selected` on the same record while it stays visible; once it does
/// not, snap to the nearest visible worker after it, then before it. An
/// empty visible set leaves `selected` alone — the preview shows the
/// no-match hint instead of a worker.
fn snap_into(selected: &mut usize, workers_len: usize, shown: &[usize]) {
    if shown.is_empty() {
        *selected = (*selected).min(workers_len.saturating_sub(1));
        return;
    }
    if shown.contains(selected) {
        return;
    }
    *selected = shown
        .iter()
        .find(|&&i| i > *selected)
        .or_else(|| shown.iter().rev().find(|&&i| i < *selected))
        .copied()
        .unwrap_or(*selected);
}

/// Snap the selection onto the shown set, computing it from `app`.
pub fn snap_selection(app: &mut App) {
    let next = if let Some(shown) = shown_indices(app) {
        let len = app.workers.len();
        let mut selected = app.selected;
        snap_into(&mut selected, len, &shown);
        selected
    } else {
        app.selected.min(app.workers.len().saturating_sub(1))
    };
    select(app, next);
}

/// Forget the capture: the session the preview was taken from is gone, or
/// the record behind it changed. Clears the parked offset too, so a later
/// capture opens at the live tail instead of at an offset that meant
/// something about the previous text.
pub fn invalidate_preview(app: &mut App) {
    app.preview_for.clear();
    app.preview_activity = None;
    app.preview_scroll = 0;
}

/// Point the dashboard at another worker. Moving the selection is the moment
/// the preview stops being about the same text, so the parked offset resets
/// to the tail; every caller goes through here so no path can forget it.
pub fn select(app: &mut App, index: usize) {
    if app.selected != index {
        app.preview_scroll = 0;
    }
    app.selected = index;
}

/// Move the selection to the next (or previous) *shown* worker. Direction is
/// ±1. Without a filter this is the plain list walk.
fn move_selection(app: &mut App, dir: i32) {
    if app.workers.is_empty() {
        return;
    }
    let Some(shown) = shown_indices(app) else {
        let next = if dir > 0 {
            (app.selected + 1).min(app.workers.len() - 1)
        } else {
            app.selected.saturating_sub(1)
        };
        select(app, next);
        return;
    };
    if shown.is_empty() {
        return;
    }
    let pos = shown
        .iter()
        .position(|&i| i == app.selected)
        .map(|p| p as i32 + dir)
        .unwrap_or(0)
        .clamp(0, shown.len() as i32 - 1) as usize;
    select(app, shown[pos]);
}

/// Jump to the first or last shown worker.
fn jump_selection(app: &mut App, last: bool) {
    if app.workers.is_empty() {
        return;
    }
    let Some(shown) = shown_indices(app) else {
        let next = if last { app.workers.len() - 1 } else { 0 };
        select(app, next);
        return;
    };
    if shown.is_empty() {
        return;
    }
    let next = if last { *shown.last().unwrap() } else { shown[0] };
    select(app, next);
}


/// The preview pane: what the selected worker is, what it was asked to do,
/// and the tail of its terminal. Fills exactly `height` rows.
fn draw_preview(rows: &mut [String], app: &App, shown: &Option<Vec<usize>>, width: usize, height: usize) {
    if rows.is_empty() || width < 8 {
        return;
    }
    for row in rows.iter_mut() {
        *row = blank_row(width, "");
    }
    let hint_row = height - 1;
    // A filter must never wedge the preview: when it hides the selected
    // worker (or matches nothing at all) the preview is cleared and a hint
    // takes its place.
    let selected = app.selected.min(app.workers.len().saturating_sub(1));
    let hidden = shown
        .as_ref()
        .is_some_and(|s| !s.is_empty() && !s.contains(&selected));
    let no_match = shown.as_ref().is_some_and(|s| s.is_empty());
    if no_match {
        let hints = [
            "No worker matches the filter.",
            "",
            "The list stays filtered until the",
            "filter is cleared (/, then esc).",
            "",
            "/       filter the list",
            "esc     clear the filter",
        ];
        for (i, hint) in hints.iter().enumerate() {
            if 1 + i >= hint_row {
                break;
            }
            let mut line = Line::new(width);
            line.push(if hint.is_empty() { FAINT } else { MUTED }, hint);
            put_row(rows, 1 + i, line);
        }
        return;
    }
    let agent = if hidden { None } else { app.workers.get(selected) };
    let Some(agent) = agent else {
        let hints = [
            "Start an isolated harness session.",
            "",
            "Every worker gets its own tmux session,",
            "working directory and status.",
            "",
            "n       new worker",
            "j / k   move",
            "enter   jump into the session",
            "q       quit",
            "",
            "Harnesses live in .multiplexeur/config.toml",
        ];
        for (i, hint) in hints.iter().enumerate() {
            if 1 + i >= hint_row {
                break;
            }
            let mut line = Line::new(width);
            line.push(if hint.is_empty() { FAINT } else { MUTED }, hint);
            put_row(rows, 1 + i, line);
        }
        return;
    };

    let (dot, color) = status_style(agent.status_label());
    let plan = preview_plan(agent, height);
    let output: Vec<&str> = app.preview.lines().collect();
    // One clamp, used by both the readout and the window: parked views past the
    // end of the capture (a shrink, a re-capture) fall back to the oldest line
    // instead of drawing an empty pane.
    let scroll = app
        .preview_scroll
        .min(output.len().saturating_sub(plan.available));
    let mut head = Line::new(width);
    head.push_data(BOLD, &agent.name);
    head.push("", "  ");
    head.push(color, dot);
    head.push_data(color, &format!(" {}", agent.status_label()));
    // Where the parked window sits in the capture, right-aligned on the head
    // row: the offset itself lives in `App`, so this is only the readout.
    let note = preview_note(plan.available, scroll, output.len());
    if !note.is_empty() {
        let room = width.saturating_sub(head.used + display_width(&note) + 1);
        head.spaces(room);
        head.push(FAINT, &note);
    }
    put_row(rows, 0, head);

    let mut row = 2;
    let mut meta = Line::new(width);
    meta.push(MUTED, "harness ");
    meta.push_data(FG, &agent.harness);
    meta.push(FAINT, "  ·  ");
    meta.push(MUTED, "age ");
    meta.push(FG, &human_age(agent.created));
    put_row(rows, row, meta);
    row += 1;
    let mut dir = Line::new(width);
    dir.push(MUTED, "dir ");
    dir.push_data(BLUE, &agent.dir.display().to_string());
    put_row(rows, row, dir);
    row += 1;
    let mut session = Line::new(width);
    session.push(MUTED, "tmux ");
    session.push_data(FAINT, &agent.session);
    put_row(rows, row, session);
    row += 1;
    if !agent.objective.is_empty() {
        let mut objective = Line::new(width);
        objective.push(MUTED, "objective ");
        objective.push_data(FG, &agent.objective);
        put_row(rows, row, objective);
        row += 1;
    }
    // Only worth a row when the worker actually restricts one of them.
    if !agent.sandbox.is_empty() || agent.mx_tools.is_some() {
        let tools = agent
            .mx_tools
            .as_ref()
            .map(|names| {
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(",")
                }
            })
            .unwrap_or_else(|| "all".to_string());
        let mut limits = Line::new(width);
        limits.push(MUTED, "sandbox ");
        limits.push(
            FG,
            if agent.sandbox.is_empty() {
                "none"
            } else {
                &agent.sandbox
            },
        );
        limits.push(FAINT, "  ·  ");
        limits.push(MUTED, "tools ");
        limits.push_data(FG, &tools);
        put_row(rows, row, limits);
    }

    // What the worker was asked to do, then the live tail. The task section
    // keeps at least a third of the pane; the output takes the rest.
    if plan.task_rule > 0 {
        put_rule(rows, plan.task_rule, width, "TASK");
        let task = if agent.task.trim().is_empty() {
            "No task yet — jump in and start working.".to_string()
        } else {
            agent.task.to_string()
        };
        for (row, part) in (plan.task_rule + 1..).zip(wrap(&task, width)) {
            if row >= plan.task_limit {
                break;
            }
            let mut line = Line::new(width);
            line.push(FG, &part);
            put_row(rows, row, line);
        }
    }
    if plan.output_rule > 0 {
        let len = output.len();
        let available = plan.available;
        let start = len.saturating_sub(available.saturating_add(scroll));
        let end = (start + available).min(len);
        put_rule(rows, plan.output_rule, width, "OUTPUT");
        for (offset, text) in output[start..end].iter().enumerate() {
            let mut line = Line::new(width);
            line.push_data(FG, text);
            put_row(rows, plan.output_rule + 1 + offset, line);
        }
    }

    let mut hint = Line::new(width);
    hint.push(FAINT, "enter");
    hint.push(MUTED, " jump into session   ");
    hint.push(
        FAINT,
        if app.preview_for.as_str() == &*agent.session {
            "refreshing every 2s"
        } else {
            "loading preview"
        },
    );
    put_row(rows, hint_row, hint);
}

/// Where the task and output sections land inside the preview body.
#[derive(Clone, Copy)]
struct PreviewPlan {
    /// Row of the TASK rule, or 0 when the pane is too short for a body.
    task_rule: usize,
    /// First row past the task lines.
    task_limit: usize,
    /// Row of the OUTPUT rule, or 0 when the pane is too short for output.
    output_rule: usize,
    /// Capture lines the output section fits at once.
    available: usize,
}

/// The vertical split of the preview pane, computed before anything is drawn so
/// the head row can report the window the body is about to show.
fn preview_plan(agent: &Worker, height: usize) -> PreviewPlan {
    let hint_row = height.saturating_sub(1);
    let body_end = hint_row.saturating_sub(1);
    let mut row = 2;
    row += 3; // harness, dir, tmux
    if !agent.objective.is_empty() {
        row += 1;
    }
    if !agent.sandbox.is_empty() || agent.mx_tools.is_some() {
        row += 1;
    }
    let mut plan = PreviewPlan {
        task_rule: 0,
        task_limit: 0,
        output_rule: 0,
        available: 0,
    };
    if row + 3 < body_end {
        row += 1;
        plan.task_rule = row;
        row += 1;
        let output_room = ((body_end.saturating_sub(row)) / 2).max(3);
        plan.task_limit = body_end.saturating_sub(output_room);
        row = row.max(plan.task_limit);
    }
    if row + 3 < body_end {
        plan.output_rule = row;
        plan.available = body_end.saturating_sub(row + 1);
    }
    plan
}

/// Capture lines the preview pane can show right now.
///
/// The painter computes this from the pane it was handed; key handling runs one
/// step earlier, so it recomputes the same split from `App.size` and the
/// selected record. Keeping one formula for both is what stops a scroll key from
/// parking the view past the end of the buffer.
pub fn preview_window(app: &App) -> usize {
    // `compose` gives the preview pane `height - 3` rows: the header, the rule
    // under it, and the key bar are outside it.
    let body = app.size.1.saturating_sub(3);
    match app.workers.get(app.selected) {
        Some(agent) => preview_plan(agent, body).available.max(1),
        None => 24,
    }
}

/// Lines in the current capture.
pub fn preview_len(app: &App) -> usize {
    app.preview.lines().count()
}

/// Furthest the view can be parked from the tail: everything older than one
/// windowful.
pub fn max_preview_scroll(app: &App) -> usize {
    preview_len(app).saturating_sub(preview_window(app))
}

/// True when the capture is longer than the pane, i.e. scrolling does something.
pub fn preview_scrollable(app: &App) -> bool {
    max_preview_scroll(app) > 0
}

/// Scroll the preview by whole pages. Positive pages walk into the past (the
/// PageUp direction), negative pages walk back towards the live tail.
pub fn scroll_preview(app: &mut App, pages: i32) {
    app.preview_scroll = clamp_scroll(
        app.preview_scroll,
        pages,
        preview_window(app),
        max_preview_scroll(app),
    );
}

/// Park the view on the oldest captured line.
pub fn scroll_preview_start(app: &mut App) {
    app.preview_scroll = max_preview_scroll(app);
}

/// Return to the live tail: follow mode.
pub fn scroll_preview_end(app: &mut App) {
    app.preview_scroll = 0;
}

/// Re-park the view after a new capture landed in `app.preview`.
///
/// `before` is `preview_len` taken just before the capture replaced the text.
/// The offset counts back from the tail, so a parked view adds the lines the
/// capture gained to stay on the same text, while a view already at the tail
/// stays at zero and follows the new output.
pub fn after_capture(app: &mut App, before: usize) {
    if app.preview_scroll > 0 {
        let after = preview_len(app);
        app.preview_scroll = app
            .preview_scroll
            .saturating_add(after.saturating_sub(before));
    }
}

/// `lines 97-120 of 120`, or empty when the whole capture already fits.
fn preview_note(available: usize, scroll: usize, len: usize) -> String {
    if available == 0 || len <= available {
        return String::new();
    }
    let start = len.saturating_sub(available.saturating_add(scroll));
    let end = (start + available).min(len);
    format!("lines {}-{} of {}", start + 1, end.max(start + 1), len)
}

/// A section label: `─ label ─────` across the pane.
fn put_rule(rows: &mut [String], row: usize, width: usize, label: &str) -> usize {
    let mut line = Line::new(width);
    line.push(FAINT, "─ ");
    line.push(MUTED, label);
    line.push(FAINT, " ");
    let filled = line.used;
    line.push(FAINT, &"─".repeat(width.saturating_sub(filled)));
    put_row(rows, row, line);
    row + 1
}

fn draw_new_form(frame: &mut Frame, app: &App, form: &NewAgentForm, width: usize, height: usize) {
    let fw = frame.width();
    // The form grew two rows for sandbox and mx tools; below this the info
    // line and the error line would overlap the border.
    if height < 21 || width < 50 {
        let room = width.saturating_sub(4);
        let mut line = Line::new(room);
        line.push(
            &format!("{}{}", BG_DIM, YELLOW),
            "terminal too small for the new-worker form (need 50x21)",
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
    let h = 19;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    // The interior is narrower than the box: a border, a space, the text,
    // a space, a border.
    let inner = w.saturating_sub(4);
    draw_box(frame.rows_mut(), fw, x, y, w, h);

    // Every row is composed in one go, borders included: composing a row
    // twice would erase the first pass.
    let stamp = |frame: &mut Frame, row: usize, line: Line| {
        set_box_row(frame.rows_mut(), row, fw, x, w, line);
    };

    let Some(harness) = app.cfg.harnesses.get(form.harness_idx) else {
        let mut line = Line::new(inner);
        line.push(RED, "No harness is configured.");
        stamp(frame, y, line);
        let mut hint = Line::new(inner);
        hint.push(FAINT, "esc close   edit .multiplexeur/config.toml");
        stamp(frame, y + h - 3, hint);
        return;
    };

    let mut header = Line::new(inner);
    header.push(ACCENT, "+");
    header.push(BOLD, " new worker");
    header.push(MUTED, "   isolated harness session");
    stamp(frame, y, header);

    let labels = ["name", "harness", "sandbox", "task", "mx tools"];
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
                // Index 0 is "no sandbox"; the configured profiles follow.
                let name = form
                    .sandbox_idx
                    .checked_sub(1)
                    .and_then(|i| app.cfg.sandboxes.get(i))
                    .map(|s| s.name.clone());
                let mut value = Line::new(field);
                match &name {
                    Some(name) => value.push(FG, name),
                    None => value.push(FAINT, "none"),
                }
                if app.cfg.sandboxes.is_empty() {
                    value.push(FAINT, "  (add [sandboxes.NAME])");
                } else if focused {
                    value.push(ACCENT, "  ◀▶");
                }
                row.append(value);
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

        // The harness and sandbox rows take a second line for their arrows,
        // so the marker sits under the value and nothing shifts sideways.
        let arrows = match idx {
            1 if focused => Some(ACCENT),
            2 if focused && !app.cfg.sandboxes.is_empty() => Some(ACCENT),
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
            app.cfg
                .harnesses
                .iter()
                .map(|h| h.name.as_str())
                .collect::<Vec<_>>()
                .join(" / ")
        ),
        2 => format!(
            "sandboxes: {}",
            if app.cfg.sandboxes.is_empty() {
                "none configured".to_string()
            } else {
                app.cfg
                    .sandboxes
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" / ")
            }
        ),
        4 => "mx tools: blank inherits from the parent; parent-only = message_parent".to_string(),
        _ => format!(
            "starts {} in a new tmux session · leave task empty to open it interactively",
            harness.label
        ),
    };
    for (offset, part) in wrap(&info, inner).into_iter().take(2).enumerate() {
        let mut line = Line::new(inner);
        line.push(FAINT, &part);
        stamp(frame, y + 12 + offset, line);
    }

    if let Some(err) = &form.error {
        let mut line = Line::new(inner);
        line.push(RED, err);
        stamp(frame, y + 15, line);
    }

    let mut actions = Line::new(inner);
    actions.push(FAINT, "tab next   shift-tab back   enter create   esc cancel");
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Compose a frame and paint it into one string, the way the dashboard
    /// does. `full_clear` mirrors the screen clear the terminal issues itself.
    fn frame_text(app: &App, width: usize, height: usize, full_clear: bool) -> String {
        let frame = compose(app, width, height);
        let mut out = String::new();
        if full_clear {
            out.push_str("\x1b[2J");
        }
        out.push_str("\x1b[?25l");
        paint(&frame, None, &mut out);
        out
    }

    fn app_with(screen: Screen) -> App {
        App {
            root: std::path::PathBuf::from("/tmp/project"),
            cfg: Config::default(),
            workers: Vec::new(),
            selected: 0,
            screen,
            preview: String::new(),
            preview_scroll: 0,
            preview_for: String::new(),
            preview_activity: None,
            toast: None,
            orchestrator: String::new(),
            quit: false,
            size: (100, 30),
            filter: Field::new(""),
            filtering: false,
            log: Vec::new(),
            log_scroll: 0,
            feed: HashMap::new(),
            seen: HashMap::new(),
        }
    }


    #[test]
    fn place_never_erases_beyond_the_written_text() {
        let mut buf = String::new();
        place(&mut buf, 4, 3, "short");
        assert_eq!(buf, "\x1b[4;3Hshort");
        // Row addresses above 9 must not be formatted with a `format!` pass.
        let mut big = String::new();
        place(&mut big, 120, 400, "x");
        assert_eq!(big, "\x1b[120;400Hx");
    }

    #[test]
    fn every_frame_row_covers_its_width() {
        // A row the composer never writes stays an empty string, and paint
        // turns that into a bare cursor move: whatever a previous, wider frame
        // left there survives. Every row of a composed frame must therefore
        // carry its full width.
        let mut app = app_with(Screen::Browse);
        app.workers = vec![worker_named("alpha", "running"), worker_named("beta", "waiting")];
        app.workers[1].parent = "alpha".into();
        for (width, height) in [(48, 12), (80, 20), (100, 30), (150, 40)] {
            let frame = compose(&app, width, height);
            for row in 0..height {
                let text = frame.row(row);
                assert!(!text.is_empty(), "{width}x{height} row {row} is empty");
                let visible = crate::util::display_width(&strip_escapes(text));
                assert!(
                    visible <= width,
                    "{width}x{height} row {row} is {visible} wide: {text:?}"
                );
            }
        }
    }

    #[test]
    fn a_too_small_frame_blank_fills_every_row() {
        let app = app_with(Screen::Browse);
        // Shrinking onto a too-small terminal used to leave the previous
        // frame's cells behind: an empty row is only a cursor move, not an
        // erase, so every row must carry the frame's full width of blanks.
        for (width, height) in [(40, 20), (47, 12), (30, 6), (48, 11)] {
            let frame = compose(&app, width, height);
            for row in 0..height {
                let text = frame.row(row);
                assert!(!text.is_empty(), "{width}x{height} row {row} is empty");
                assert_eq!(
                    crate::util::display_width(&strip_escapes(text)),
                    width,
                    "{width}x{height} row {row} width"
                );
            }
            assert!(frame.row(1.min(height - 1)).contains("need 48x12"));
        }
    }

    #[test]
    fn paint_only_rewrites_changed_rows() {
        let app = app_with(Screen::Browse);
        let first = compose(&app, 80, 24);
        let mut out = String::new();
        paint(&first, None, &mut out);
        assert_eq!(out.matches(";1H").count(), 24, "first paint writes it all");
        let mut idle = String::new();
        paint(&first, Some(&first), &mut idle);
        assert!(idle.is_empty(), "an identical frame must write nothing");
        let mut second = compose(&app, 80, 24);
        second.put(5, "changed".to_string());
        let mut delta = String::new();
        paint(&second, Some(&first), &mut delta);
        assert_eq!(delta.matches(";1H").count(), 1, "only the changed row");
        assert!(delta.contains("changed"));
    }

    #[test]
    fn overlays_have_their_own_screen_id() {
        let app = app_with(Screen::New(NewAgentForm::new(&Config::default())));
        assert_eq!(screen_id(&app), 1);
        assert_eq!(screen_id(&app_with(Screen::Browse)), 0);
    }

    #[test]
    fn external_strings_cannot_inject_escape_sequences() {
        let mut app = app_with(Screen::Browse);
        app.workers.push(crate::registry::Worker {
            name: "evil".into(),
            harness: "omp".into(),
            task: "x\x1b[2Jy\u{9b}2J".into(),
            dir: std::path::PathBuf::from("/tmp/\x1b]8;;http://x\x07").into(),
            session: "mx-evil".into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: "".into(),
            mx_tools: None,
            objective: "".into(),
        });
        let frame = frame_text(&app, 100, 30, false);
        // Our own styling uses ESC, so look for the injected payloads only.
        assert!(!frame.contains("\x1b[2J"), "CSI injection survived");
        assert!(!frame.contains("\u{9b}"), "C1 CSI injection survived");
        assert!(!frame.contains("http://x"), "OSC payload survived");
        assert!(!frame.contains("\x07"), "BEL survived");
    }

    #[test]
    fn task_is_visible_at_common_heights() {
        let mut app = app_with(Screen::Browse);
        app.workers.push(crate::registry::Worker {
            name: "w".into(),
            harness: "omp".into(),
            task: "visible task text".into(),
            dir: std::path::PathBuf::from("/tmp").into(),
            session: "mx-w".into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: "".into(),
            mx_tools: None,
            objective: "".into(),
        });
        for height in [18, 19, 20, 24] {
            let frame = frame_text(&app, 100, height, false);
            assert!(
                frame.contains("visible task text"),
                "task missing at height {height}"
            );
        }
    }

    #[test]
    fn a_worker_shows_the_objective_it_belongs_to() {
        let mut app = app_with(Screen::Browse);
        app.workers.push(crate::registry::Worker {
            name: "w".into(),
            harness: "omp".into(),
            task: "x".into(),
            dir: std::path::PathBuf::from("/tmp").into(),
            session: "mx-w".into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: "".into(),
            mx_tools: None,
            objective: "de-risk-mx".into(),
        });
        let frame = frame_text(&app, 100, 30, false);
        // Styling splits the label from the slug, so assert on the parts.
        assert!(
            frame.contains("objective ") && frame.contains("de-risk-mx"),
            "the preview must name the shared objective\n{frame}"
        );
        let plain = strip_escapes(&frame);
        assert!(
            plain.contains("1 objective"),
            "the list header must count the objectives\n{plain}"
        );
    }

    /// Drop SGR/CSI sequences so a test can assert on what a human reads.
    fn strip_escapes(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch != '\x1b' {
                out.push(ch);
                continue;
            }
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        }
        out
    }

    #[test]
    fn toast_survives_narrow_terminals() {
        let mut app = app_with(Screen::Browse);
        app.toast = Some(("saved".to_string(), 0));
        for width in [60, 80, 120] {
            let frame = frame_text(&app, width, 24, false);
            assert!(
                frame.contains("saved") || frame.contains("av"),
                "toast missing at width {width}\n{frame}"
            );
        }
    }

    /// Captured pane text reaches the preview row through `push_data`, so a
    /// tab in the output is expanded before it is measured: the row stays
    /// exactly `width` and holds no control character the terminal could act
    /// on.
    #[test]
    fn preview_rows_hold_no_tab_or_carriage_return() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        app.preview = "line one\twith a tab\rline two 中文 🚀".to_string();
        app.preview_for = app.workers[0].session.clone().into();
        // Below 48x12 `compose` short-circuits to the "need 48x12" notice.
        for width in [48, 80, 150] {
            let frame = compose(&app, width, 24);
            let mut saw_output = false;
            for row in 0..24 {
                let plain = strip_escapes(frame.row(row));
                assert_eq!(
                    display_width(&plain),
                    width,
                    "row {row} at {width}: {plain:?}"
                );
                assert!(!plain.contains('\t'), "row {row} kept a tab: {plain:?}");
                assert!(
                    !plain.contains('\r'),
                    "row {row} kept a carriage return: {plain:?}"
                );
                if plain.contains("line one") {
                    saw_output = true;
                    assert!(
                        plain.contains("line one    with a tab"),
                        "tab was not expanded to four columns: {plain:?}"
                    );
                }
            }
            assert!(saw_output, "preview output never reached a row at {width}");
        }
    }

    /// A capture longer than the pane: `lines 1..=120`.
    fn long_capture() -> String {
        (1..=120)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn scrolled_app(lines: usize, scroll: usize, size: (usize, usize)) -> App {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        app.size = size;
        app.preview = long_capture();
        app.preview_scroll = scroll.min(lines);
        app.preview_for = app.workers[0].session.to_string();
        app
    }

    #[test]
    fn preview_scroll_clamps_at_both_ends() {
        let mut app = scrolled_app(120, 0, (80, 24));
        let window = preview_window(&app);
        let max = max_preview_scroll(&app);
        assert!(window > 0 && max > 0, "fixture must not fit the capture");
        for _ in 0..(max / window + 3) {
            handle_key(&mut app, Key::PageUp);
        }
        assert_eq!(app.preview_scroll, max, "page up stops at the oldest line");
        // A stale offset (the capture shrank under a parked view) is clamped
        // first, so one page-down from "past the end" lands one page below the
        // end rather than wrapping or doing nothing.
        app.preview_scroll = usize::MAX;
        handle_key(&mut app, Key::PageDown);
        assert_eq!(
            app.preview_scroll,
            max.saturating_sub(window),
            "a wild offset is clamped before the step is applied"
        );
        app.preview_scroll = max;
        for _ in 0..(max / window + 3) {
            handle_key(&mut app, Key::PageDown);
        }
        assert_eq!(app.preview_scroll, 0, "page down stops at the live tail");
        handle_key(&mut app, Key::Home);
        assert_eq!(app.preview_scroll, max, "home parks on the oldest line");
        handle_key(&mut app, Key::End);
        assert_eq!(app.preview_scroll, 0, "end returns to the tail");
    }

    #[test]
    fn a_short_capture_does_not_scroll() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        app.size = (80, 24);
        app.preview = "one\ntwo\nthree".to_string();
        assert!(!preview_scrollable(&app));
        handle_key(&mut app, Key::PageUp);
        assert_eq!(app.preview_scroll, 0, "nothing to walk back to");
        assert!(
            !footer_keys(&app, 200).contains("pgup"),
            "scroll keys stay off the bar when the capture fits"
        );
    }

    #[test]
    fn changing_the_selection_returns_the_view_to_the_tail() {
        let mut app = scrolled_app(120, 40, (80, 24));
        app.workers.push(worker_named("beta", "done"));
        assert!(app.preview_scroll > 0);
        handle_key(&mut app, Key::Down);
        assert_eq!(app.selected, 1);
        assert_eq!(app.preview_scroll, 0, "the new worker starts at its tail");
        app.preview_scroll = 30;
        handle_key(&mut app, Key::Up);
        assert_eq!(app.selected, 0);
        assert_eq!(app.preview_scroll, 0);
        // The same record re-selected is not a change: only a real move resets.
        app.preview_scroll = 12;
        handle_key(&mut app, Key::Up);
        assert_eq!(app.selected, 0);
        assert_eq!(app.preview_scroll, 12, "a clamped no-op keeps the view");
    }

    #[test]
    fn a_parked_view_holds_its_text_while_a_tail_view_follows() {
        // Parked: 30 lines off the tail, then a capture that gained 5 lines.
        let mut app = scrolled_app(120, 30, (80, 24));
        let before = preview_len(&app);
        app.preview.push_str("\nline 121\nline 122\nline 123\nline 124\nline 125");
        after_capture(&mut app, before);
        assert_eq!(
            app.preview_scroll, 35,
            "the offset grew by the lines the capture gained, so the same text stays put"
        );
        // Following: at the tail, the newest line stays on the last row.
        let mut app = scrolled_app(120, 0, (80, 24));
        let before = preview_len(&app);
        app.preview.push_str("\nline 121");
        after_capture(&mut app, before);
        assert_eq!(app.preview_scroll, 0, "follow mode rides the new output");
        // A capture that only replaced text (same length) moves nothing.
        let mut app = scrolled_app(120, 20, (80, 24));
        let before = preview_len(&app);
        after_capture(&mut app, before);
        assert_eq!(app.preview_scroll, 20);
    }

    #[test]
    fn preview_head_reports_the_window() {
        let (width, height) = (80, 24);
        let available = preview_window(&scrolled_app(120, 0, (width, height)));
        let note = |app: &App| -> String {
            let frame = compose(app, width, height);
            (0..height)
                .map(|row| strip_escapes(frame.row(row)))
                .find(|row| row.contains("lines "))
                .unwrap_or_else(|| panic!("no window readout in the frame"))
        };
        let bottom = note(&scrolled_app(120, 0, (width, height)));
        assert!(
            bottom.contains(&format!("lines {}-120 of 120", 120 - available + 1)),
            "tail window: {bottom:?}"
        );
        let top = note(&scrolled_app(120, usize::MAX, (width, height)));
        assert!(
            top.contains(&format!("lines 1-{} of 120", available)),
            "oldest window: {top:?}"
        );
        let middle = note(&scrolled_app(120, 48, (width, height)));
        assert!(middle.contains("of 120"), "middle window: {middle:?}");
        assert_ne!(middle, bottom);
        assert_ne!(middle, top);
        // A capture that fits says nothing at all.
        let mut short = filter_app(vec![worker_named("alpha", "running")]);
        short.size = (width, height);
        short.preview = "one\ntwo".to_string();
        let frame = compose(&short, width, height);
        assert!(
            !(0..height).any(|row| strip_escapes(frame.row(row)).contains("lines ")),
            "no readout when the whole capture is on screen"
        );
    }

    #[test]
    fn footer_lists_the_scroll_keys_when_the_capture_scrolls() {
        let scrolled = scrolled_app(120, 0, (80, 24));
        let keys = footer_keys(&scrolled, 160);
        assert!(keys.contains("pgup/pgdn"), "wide bar: {keys:?}");
        assert!(keys.contains("home/end"), "wide bar: {keys:?}");
        let narrow = footer_keys(&scrolled, 60);
        assert!(narrow.contains("pgup/pgdn"), "narrow bar: {narrow:?}");
        // The help box documents the same keys.
        let help = compose(&app_with(Screen::Help), 80, 24);
        let text: String = (0..24)
            .map(|row| strip_escapes(help.row(row)))
            .collect::<Vec<_>>()
            .join("\n");
        for key in ["pgup / pgdn", "home / end", "g / G"] {
            assert!(text.contains(key), "help is missing {key}: {text}");
        }
    }

    fn log_app(lines: usize, size: (usize, usize)) -> App {
        let mut app = app_with(Screen::Log);
        app.size = size;
        app.log = (1..=lines)
            .map(|n| format!("2026-11-15T14:57:0{}Z warn cli line {}", n % 10, n))
            .collect();
        app
    }

    #[test]
    fn the_log_overlay_shows_the_tail_of_the_file() {
        let app = log_app(200, (80, 24));
        let available = log_window(&app);
        assert!(available > 0 && available < 200);
        let frame = compose(&app, 80, 24);
        let rows: Vec<String> = (0..24).map(|row| strip_escapes(frame.row(row))).collect();
        let text = rows.join("\n");
        assert!(text.contains("mx.log"), "no box title: {text}");
        assert!(
            text.contains(&format!("line 200")),
            "the newest line must be on screen: {text}"
        );
        assert!(text.contains(&format!("of 200")), "no window readout: {text}");
        assert!(
            text.contains(&format!("{}-200 of 200", 200 - available + 1)),
            "tail window is wrong: {text}"
        );
        // Oldest lines are off screen until the view is parked there.
        assert!(!text.contains("line 1 "), "the tail shows the oldest line: {text}");
        let mut parked = log_app(200, (80, 24));
        scroll_log_start(&mut parked);
        let frame = compose(&parked, 80, 24);
        let parked_text: String = (0..24)
            .map(|row| strip_escapes(frame.row(row)))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(parked_text.contains("line 1 "), "home does not reach the start");
        assert!(parked_text.contains(&format!("1-{} of 200", available)));
    }

    #[test]
    fn the_log_overlay_dismisses_without_quitting() {
        for key in [Key::Char('L'), Key::Esc, Key::Char('q'), Key::CtrlC] {
            let mut app = log_app(20, (80, 24));
            app.quit = false;
            let action = handle_key(&mut app, key);
            assert!(action.is_none(), "{:?} returned an action", key);
            assert!(matches!(app.screen, Screen::Browse), "{:?} did not close", key);
            assert!(!app.quit, "{:?} quit the dashboard", key);
            assert!(app.log.is_empty(), "{:?} kept the log text", key);
        }
    }

    #[test]
    fn the_log_overlay_has_its_own_screen_id() {
        let browse = app_with(Screen::Browse);
        let help = app_with(Screen::Help);
        let log = app_with(Screen::Log);
        let ids = [screen_id(&browse), screen_id(&help), screen_id(&log)];
        assert_ne!(ids[2], ids[0], "the log must clear the screen on open");
        assert_ne!(ids[2], ids[1], "the log must not share the help id");
        // Opening and closing are the only transitions that matter, and both
        // change the id: the loop clears whenever it differs from the last one.
    }

    #[test]
    fn the_log_overlay_is_exactly_the_frame_width() {
        // A poisoned log: an escape sequence, CJK, a tab, and a line far wider
        // than any terminal. The box clips all of them.
        let mut app = app_with(Screen::Log);
        app.log = vec![
            "2026-11-15T14:57:06Z error cli \x1b[2J\x1b[31mred\x1b[0m 中文 🚀 tab\there".to_string(),
            format!("2026-11-15T14:57:07Z warn tmux {}", "x".repeat(4000)),
            "2026-11-15T14:57:08Z warn cli ❤️ 👨‍👩 🇫🇷".to_string(),
        ];
        for (width, height) in [(48, 12), (80, 24), (150, 40), (200, 50)] {
            app.size = (width, height);
            assert_rows_exact(&app, "log overlay", width, height);
        }
        let frame = compose(&app, 150, 40);
        let text: String = (0..40)
            .map(|row| strip_escapes(frame.row(row)))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("中文 🚀"), "wide text vanished: {text}");
        assert!(text.contains("tab    here"), "tab was not expanded: {text}");
    }

    #[test]
    fn an_empty_log_says_so_instead_of_drawing_a_blank_box() {
        let mut app = app_with(Screen::Log);
        app.size = (80, 24);
        let frame = compose(&app, 80, 24);
        let text: String = (0..24)
            .map(|row| strip_escapes(frame.row(row)))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("mx.log"), "no box title: {text}");
        assert!(text.contains("Nothing logged yet"), "no hint: {text}");
        assert_rows_exact(&app, "empty log", 80, 24);
    }

    #[test]
    fn log_scrolling_clamps_at_both_ends() {
        let mut app = log_app(200, (80, 24));
        let window = log_window(&app);
        let max = max_log_scroll(&app);
        assert!(max > window, "fixture must be longer than the box");
        for _ in 0..(max / window + 3) {
            handle_key(&mut app, Key::PageUp);
        }
        assert_eq!(app.log_scroll, max);
        for _ in 0..(max / window + 3) {
            handle_key(&mut app, Key::PageDown);
        }
        assert_eq!(app.log_scroll, 0);
        handle_key(&mut app, Key::Home);
        assert_eq!(app.log_scroll, max, "home parks on the oldest line");
        handle_key(&mut app, Key::End);
        assert_eq!(app.log_scroll, 0, "end returns to the newest line");
        // A short log does not scroll and does not advertise scrolling.
        let mut short = log_app(3, (80, 24));
        assert!(!log_scrollable(&short));
        handle_key(&mut short, Key::PageUp);
        assert_eq!(short.log_scroll, 0);
        assert!(!footer_keys(&short, 200).contains("pgup"));
    }

    /// A long token has to be broken on rendered-cluster boundaries: cutting
    /// between the base of `❤️` and its variation selector, or inside a ZWJ
    /// family, draws columns the code points do not predict and overflows the
    /// row the wrapped line is placed in.
    #[test]
    fn wrap_breaks_long_tokens_between_clusters() {
        let token = "❤️👨‍👩🇫🇷中文abc";
        for width in 1..=12 {
            for line in wrap(token, width) {
                assert!(
                    display_width(&line) <= width.max(2),
                    "wrap({token:?}, {width}) produced {line:?}"
                );
                // A line may end on a selector that finished its own cluster
                // (`❤️`), but never on a joiner - that cluster continues on
                // the next row - and never starts inside a cluster.
                let last = line.chars().last().unwrap_or(' ');
                assert!(
                    last != '\u{200d}',
                    "wrap({token:?}, {width}) split a join: {line:?}"
                );
                let first = line.chars().next().unwrap_or(' ');
                assert!(
                    first != '\u{200d}' && first != '\u{fe0f}' && first != '\u{fe0e}',
                    "wrap({token:?}, {width}) started a row inside a cluster: {line:?}"
                );
            }
            let joined: String = wrap(token, width).concat();
            assert_eq!(
                joined.replace(' ', ""),
                token,
                "wrap({token:?}, {width}) lost or duplicated characters"
            );
        }
    }

    #[test]
    fn wrap_preserves_indentation() {
        let lines = wrap("  fn main() {\n    run();\n  }", 40);
        assert_eq!(lines, vec!["  fn main() {", "    run();", "  }"]);
    }

    #[test]
    fn delete_shortcut_asks_for_confirmation() {
        let agent = crate::registry::Worker {
            name: "old".into(),
            harness: "claude".into(),
            task: "t".into(),
            dir: std::path::PathBuf::from("/tmp").into(),
            session: "mx-old".into(),
            created: 0,
            updated: 0,
            status: "done".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: "".into(),
            mx_tools: None,
            objective: "".into(),
        };
        let mut app = app_with(Screen::Browse);
        app.workers.push(agent);
        assert!(matches!(
            handle_key(&mut app, Key::Char('X')),
            Some(Action::None)
        ));
        assert!(matches!(app.screen, Screen::ConfirmDelete(ref n) if n == "old"));
        assert!(matches!(handle_key(&mut app, Key::Esc), None));
        assert!(matches!(app.screen, Screen::Browse));
    }

    #[test]
    fn delete_confirmation_emits_delete_action() {
        let mut app = app_with(Screen::ConfirmDelete("old".to_string()));
        let action = handle_key(&mut app, Key::Char('y'));
        assert!(matches!(action, Some(Action::Delete(ref n)) if n == "old"));
        assert!(matches!(app.screen, Screen::Browse));
    }

    #[test]
    fn restart_shortcut_asks_for_confirmation() {
        let agent = crate::registry::Worker {
            name: "old".into(),
            harness: "claude".into(),
            task: "t".into(),
            dir: std::path::PathBuf::from("/tmp").into(),
            session: "mx-old".into(),
            created: 0,
            updated: 0,
            status: "done".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: "".into(),
            mx_tools: None,
            objective: "".into(),
        };
        let mut app = app_with(Screen::Browse);
        app.workers.push(agent);
        assert!(matches!(
            handle_key(&mut app, Key::Char('r')),
            Some(Action::None)
        ));
        assert!(matches!(app.screen, Screen::ConfirmRestart(ref n) if n == "old"));
        assert!(handle_key(&mut app, Key::Esc).is_none());
        assert!(matches!(app.screen, Screen::Browse));
    }

    #[test]
    fn restart_confirmation_emits_restart_action() {
        let mut app = app_with(Screen::ConfirmRestart("old".to_string()));
        let action = handle_key(&mut app, Key::Char('y'));
        assert!(matches!(action, Some(Action::Restart(ref n)) if n == "old"));
        assert!(matches!(app.screen, Screen::Browse));
    }

    #[test]
    fn restart_confirm_renders_without_touching_the_action() {
        let app = app_with(Screen::ConfirmRestart("old".to_string()));
        let frame = frame_text(&app, 100, 30, true);
        assert!(frame.contains("Restart"));
        assert!(frame.contains("old"));
    }

    #[test]
    fn tiny_screen_blocks_destructive_actions() {
        let mut app = app_with(Screen::ConfirmDelete("old".to_string()));
        app.size = (40, 10);
        assert!(handle_key(&mut app, Key::Char('y')).is_none());
        assert!(matches!(app.screen, Screen::ConfirmDelete(_)));
    }

    #[test]
    fn form_blocks_spawn_when_not_renderable() {
        let mut app = app_with(Screen::New(NewAgentForm::new(&Config::default())));
        app.size = (60, 15);
        if let Screen::New(form) = &mut app.screen {
            form.name.text = "agent".to_string();
            form.name.cursor = 5;
        }
        assert!(handle_key(&mut app, Key::Enter).is_none());
        assert!(matches!(app.screen, Screen::New(_)));
    }

    #[test]
    fn form_shows_sandbox_and_tool_rows() {
        let mut cfg = Config::default();
        cfg.sandboxes.push(crate::config::Sandbox {
            name: "strict".into(),
            command: "bwrap".into(),
            read_only: vec!["/".into()],
            writable: vec!["{dir}".into()],
            network: crate::config::NetworkMode::Shared,
            allow_domains: Vec::new(),
            devices: true,
            unshare_user: false,
            unshare_cgroup: false,
            mask_sockets: true,
            protect_repo: true,
            extra_args: vec![],
        });
        let mut app = app_with(Screen::New(NewAgentForm::new(&cfg)));
        // `app_with` starts from the default config; the form reads profiles
        // from the app, not from the screen.
        app.cfg = cfg;
        if let Screen::New(form) = &mut app.screen {
            form.sandbox_idx = 1;
        }
        let frame = frame_text(&app, 100, 30, true);
        for label in ["sandbox", "mx tools", "strict", "parent-only"] {
            assert!(frame.contains(label), "{label} missing from the form");
        }
    }

    /// Every row of a box must carry its own sides. A dialog whose text rows
    /// were stamped without them looked like a box with the middle punched
    /// out, which is exactly what the missing sides looked like on screen.
    #[test]
    fn every_box_row_keeps_its_sides() {
        let mut app = app_with(Screen::Browse);
        app.workers.push(crate::registry::Worker {
            name: "review".into(),
            harness: "omp".into(),
            task: "check the diff".into(),
            dir: std::path::PathBuf::from("/tmp/project").into(),
            session: "mx-review".into(),
            created: 1,
            updated: 1,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: "".into(),
            mx_tools: None,
            objective: "".into(),
        });
        for screen in [
            Screen::ConfirmKill("review".into()),
            Screen::ConfirmRestart("review".into()),
            Screen::ConfirmDelete("review".into()),
        ] {
            app.screen = screen;
            let frame = compose(&app, 100, 30);
            // The dialog is 9 rows tall, centred, and its sides are the only
            // vertical bars on screen: the panes are not drawn under it.
            let sides = frame
                .rows()
                .iter()
                .filter(|row| row.matches('│').count() == 2)
                .count();
            assert_eq!(sides, 7, "six body rows plus the title row: {:?}", frame.rows());
        }
    }

    #[test]
    fn choosing_no_sandbox_is_an_explicit_none() {
        let mut cfg = Config::default();
        cfg.sandboxes.push(crate::config::Sandbox {
            name: "strict".into(),
            command: "bwrap".into(),
            read_only: vec!["/".into()],
            writable: vec!["{dir}".into()],
            network: crate::config::NetworkMode::Shared,
            allow_domains: Vec::new(),
            devices: true,
            unshare_user: false,
            unshare_cgroup: false,
            mask_sockets: true,
            protect_repo: true,
            extra_args: vec![],
        });
        let mut app = app_with(Screen::New(NewAgentForm::new(&cfg)));
        app.cfg = cfg;
        app.size = (100, 30);
        if let Screen::New(form) = &mut app.screen {
            form.name.text = "agent".into();
            form.name.cursor = 5;
            form.sandbox_idx = 0;
        }
        let action = handle_key(&mut app, Key::CtrlS);
        match action {
            Some(Action::Spawn { sandbox, mx_tools, .. }) => {
                assert_eq!(sandbox.as_deref(), Some("none"));
                assert!(mx_tools.is_none());
            }
            _ => panic!("expected a spawn action"),
        }
    }

    #[test]
    fn help_overlay_opens_and_dismisses_without_quitting() {
        let mut app = app_with(Screen::Browse);
        assert!(handle_key(&mut app, Key::Char('?')).is_none());
        assert!(matches!(app.screen, Screen::Help));
        assert_eq!(screen_id(&app), 5, "the help overlay must own the screen");
        // Every dismiss key closes the overlay without quitting.
        for key in [Key::Char('?'), Key::Char('q'), Key::Esc, Key::CtrlC] {
            app.screen = Screen::Help;
            assert!(handle_key(&mut app, key).is_none());
            assert!(matches!(app.screen, Screen::Browse));
            assert!(!app.quit);
        }
    }

    #[test]
    fn help_overlay_renders_within_the_frame_at_all_sizes() {
        let app = app_with(Screen::Help);
        for (width, height) in [(48, 12), (80, 24), (100, 30), (200, 50)] {
            let frame = compose(&app, width, height);
            let plain: Vec<String> = frame
                .rows()
                .iter()
                .map(|row| strip_escapes(row))
                .collect();
            for row in &plain {
                assert!(
                    crate::util::display_width(row) <= width,
                    "row wider than the frame at {}x{}: {:?}",
                    width,
                    height,
                    row
                );
            }
            assert!(
                plain.iter().any(|row| row.contains("keys")),
                "title missing at {}x{}",
                width,
                height
            );
            if height >= 20 {
                assert!(
                    plain.iter().any(|row| row.contains("filter the list")),
                    "filter hint missing at {}x{}",
                    width,
                    height
                );
            }
        }
    }

    fn worker_named(name: &str, status: &str) -> crate::registry::Worker {
        crate::registry::Worker {
            name: name.into(),
            harness: "omp".into(),
            task: "tick".into(),
            dir: std::path::PathBuf::from(format!("/tmp/{}", name)).into(),
            session: format!("mx-{}", name).into(),
            created: 0,
            updated: 0,
            status: status.into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            sandbox: "".into(),
            mx_tools: None,
            objective: "".into(),
        }
    }

    fn filter_app(workers: Vec<crate::registry::Worker>) -> App {
        let mut app = app_with(Screen::Browse);
        app.workers = workers;
        app
    }

    #[test]
    fn filter_matches_each_field_case_insensitively() {
        // One worker per field: name, harness, status, task.
        let mut app = filter_app(vec![
            worker_named("Alpha", "running"),
            crate::registry::Worker {
                harness: "Claude".into(),
                ..worker_named("beta", "done")
            },
            crate::registry::Worker {
                status: "ERROR".into(),
                ..worker_named("gamma", "done")
            },
            crate::registry::Worker {
                task: "Fix the LoGiN flow".into(),
                ..worker_named("delta", "done")
            },
        ]);
        for needle in ["alpha", "CLAUDE", "error", "login"] {
            app.filter = Field::new(needle);
            let shown = shown_indices(&app).expect("filter active");
            assert_eq!(shown.len(), 1, "needle {:?} should match one row", needle);
        }
        // No match: the shown set is empty, and the filter state still
        // composes without panicking.
        app.filter = Field::new("zzz-nothing");
        assert!(shown_indices(&app).unwrap().is_empty());
        let frame = frame_text(&app, 100, 30, false);
        assert!(frame.contains("no workers match"));
    }

    #[test]
    fn empty_filter_shows_every_worker() {
        let mut app = filter_app(vec![
            worker_named("Alpha", "running"),
            worker_named("beta", "done"),
        ]);
        app.filter = Field::new("");
        assert!(shown_indices(&app).is_none(), "no allocation without a filter");
    }

    #[test]
    fn selection_follows_the_same_record_while_visible() {
        let mut app = filter_app(vec![
            worker_named("alpha", "running"),
            worker_named("beta", "running"),
            worker_named("gamma", "running"),
        ]);
        app.selected = 1; // beta
        app.filter = Field::new("b");
        snap_selection(&mut app);
        assert_eq!(app.selected, 1, "beta still matches and must stay selected");
    }

    #[test]
    fn selection_clamps_into_the_shown_set_when_hidden() {
        let mut app = filter_app(vec![
            worker_named("alpha", "done"),
            worker_named("beta", "done"),
            worker_named("gamma", "done"),
        ]);
        app.selected = 0; // alpha, filtered out by "b"
        app.filter = Field::new("b");
        snap_selection(&mut app);
        assert_eq!(app.selected, 1, "must snap to the next shown row, beta");

        // The visible set shrinks further: only gamma remains.
        app.filter = Field::new("g");
        snap_selection(&mut app);
        assert_eq!(app.selected, 2);

        // Nothing is shown: the selection stays in bounds and the preview
        // shows the no-match hint.
        app.filter = Field::new("zzz");
        snap_selection(&mut app);
        assert!(app.selected < app.workers.len());
    }

    #[test]
    fn slash_opens_the_prompt_and_keys_edit_it() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        assert!(handle_key(&mut app, Key::Char('/')).is_none());
        assert!(app.filtering);
        assert_eq!(screen_id(&app), 6, "the prompt must own the screen");
        assert!(handle_key(&mut app, Key::Char('a')).is_none());
        assert!(handle_key(&mut app, Key::Char('B')).is_none());
        assert_eq!(app.filter.text, "aB");
        assert!(handle_key(&mut app, Key::Backspace).is_none());
        assert_eq!(app.filter.text, "a");
        // Enter keeps the filter applied and returns to Browse.
        assert!(handle_key(&mut app, Key::Enter).is_none());
        assert!(!app.filtering);
        assert_eq!(app.filter.text, "a");
        assert_eq!(screen_id(&app), 7, "an applied filter reflows the list");
        // Esc clears it and leaves the prompt.
        assert!(handle_key(&mut app, Key::Char('/')).is_none());
        assert!(handle_key(&mut app, Key::Esc).is_none());
        assert!(!app.filtering);
        assert_eq!(app.filter.text, "");
        assert_eq!(screen_id(&app), 0);
    }

    #[test]
    fn filter_states_have_distinct_screen_ids() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        assert_eq!(screen_id(&app), 0);
        app.filter = Field::new("a");
        assert_eq!(screen_id(&app), 7);
        app.filtering = true;
        assert_eq!(screen_id(&app), 6);
    }

    #[test]
    fn empty_filter_result_clears_the_preview_with_a_hint() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        app.selected = 0;
        app.filter = Field::new("zzz");
        let frame = frame_text(&app, 100, 30, false);
        assert!(frame.contains("No worker matches"));
    }

    #[test]
    fn navigation_moves_over_the_shown_set_only() {
        let mut app = filter_app(vec![
            worker_named("able", "done"),
            worker_named("baker", "done"),
            worker_named("cold", "done"),
        ]);
        app.filter = Field::new("a"); // able and baker match
        app.selected = 0;
        handle_key(&mut app, Key::Down);
        assert_eq!(app.selected, 1, "down moves to baker");
        handle_key(&mut app, Key::Up);
        assert_eq!(app.selected, 0);
        handle_key(&mut app, Key::Char('G'));
        assert_eq!(app.selected, 1, "G jumps to the last shown row");
        handle_key(&mut app, Key::Char('g'));
        assert_eq!(app.selected, 0, "g jumps to the first shown row");
    }

    #[test]
    fn list_rows_show_the_status_word() {
        let mut app = filter_app(vec![
            worker_named("able", "running"),
            worker_named("baker", "error"),
        ]);
        app.selected = 0;
        let frame = frame_text(&app, 100, 30, false);
        let plain = strip_escapes(&frame);
        assert!(plain.contains("able running"), "running should be spelled out");
        assert!(plain.contains("baker error"), "error should be spelled out");
    }

    fn feed_of(name: &str, lines: u64) -> crate::feed::Feed {
        crate::feed::Feed {
            name: name.to_string(),
            lines,
        }
    }

    #[test]
    fn badge_appears_after_the_channels_grow() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        // First pass: the dashboard has shown nothing, so the four lines the
        // channels already hold are unread.
        absorb_feed(&mut app, &[feed_of("alpha", 4)]);
        assert_eq!(unread_for(&app, "alpha"), 4);
        let plain = strip_escapes(&frame_text(&app, 80, 24, false));
        assert!(plain.contains("•4"), "badge missing: {plain:?}");

        // Two more lines arrive on the next pass.
        absorb_feed(&mut app, &[feed_of("alpha", 6)]);
        assert_eq!(unread_for(&app, "alpha"), 6);
        let plain = strip_escapes(&frame_text(&app, 80, 24, false));
        assert!(plain.contains("•6"), "badge missing: {plain:?}");
    }

    #[test]
    fn a_huge_badge_is_capped_on_the_row() {
        // The count itself stays exact; only the rendered token is capped, so
        // a worker with a long history cannot crowd the name off its row.
        // Driven from the two numbers the badge is made of: 10000 lines seen
        // by the feed and nothing marked as viewed. The assertion is on the
        // composed row, so the cap cannot drift away from what is drawn.
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        assert!(app.seen.is_empty(), "nothing has been viewed yet");
        absorb_feed(&mut app, &[feed_of("alpha", 10_000)]);
        assert_eq!(unread_for(&app, "alpha"), 10_000);
        let plain = strip_escapes(&frame_text(&app, 80, 24, false));
        assert!(plain.contains("•9999+"), "cap missing: {plain:?}");
        assert!(!plain.contains("•10000"), "raw count leaked: {plain:?}");
        // Exactly at the cap the exact figure still shows, and the plus
        // arrives with the next line.
        absorb_feed(&mut app, &[feed_of("alpha", 9_999)]);
        let plain = strip_escapes(&frame_text(&app, 80, 24, false));
        assert!(plain.contains("•9999"), "cap missing: {plain:?}");
        assert!(!plain.contains("•9999+"), "cap applied early: {plain:?}");
        absorb_feed(&mut app, &[feed_of("alpha", 9_998)]);
        let plain = strip_escapes(&frame_text(&app, 80, 24, false));
        assert!(plain.contains("•9998"), "one short of 9999: {plain:?}");
        assert!(!plain.contains("+"), "cap applied below the boundary: {plain:?}");
    }

    #[test]
    fn badge_clears_once_the_worker_is_viewed() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        absorb_feed(&mut app, &[feed_of("alpha", 5)]);
        assert_eq!(unread_for(&app, "alpha"), 5);
        assert!(strip_escapes(&frame_text(&app, 80, 24, false)).contains("•5"));

        mark_viewed(&mut app, "alpha");
        assert_eq!(unread_for(&app, "alpha"), 0);
        let plain = strip_escapes(&frame_text(&app, 80, 24, false));
        assert!(!plain.contains('•'), "badge survived the preview: {plain:?}");
    }

    #[test]
    fn badge_survives_a_refresh_with_no_growth() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        absorb_feed(&mut app, &[feed_of("alpha", 7)]);
        let first = strip_escapes(&frame_text(&app, 80, 24, false));
        assert!(first.contains("•7"));
        // A pass that measured the same files must not reset or grow the
        // figure: the badge is a difference between maps, not a per-pass flag.
        absorb_feed(&mut app, &[feed_of("alpha", 7)]);
        absorb_feed(&mut app, &[feed_of("alpha", 7)]);
        assert_eq!(unread_for(&app, "alpha"), 7);
        assert_eq!(strip_escapes(&frame_text(&app, 80, 24, false)), first);
    }

    #[test]
    fn a_badge_does_not_make_an_idle_tick_write() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        absorb_feed(&mut app, &[feed_of("alpha", 9)]);
        let frame = compose(&app, 80, 24);
        let mut out = String::new();
        paint(&frame, Some(&frame), &mut out);
        assert!(out.is_empty(), "null repaint wrote {} bytes", out.len());
        // And the badge is still on the row it was painted into.
        assert!(strip_escapes(&frame_text(&app, 80, 24, false)).contains("•9"));
    }

    #[test]
    fn a_vanished_worker_drops_its_badge_state() {
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        absorb_feed(&mut app, &[feed_of("alpha", 3), feed_of("beta", 1)]);
        assert_eq!(unread_for(&app, "alpha"), 3);
        absorb_feed(&mut app, &[feed_of("beta", 1)]);
        assert_eq!(unread_for(&app, "alpha"), 0);
        assert_eq!(app.feed.len(), 1, "counts outlived their record");
    }

    #[test]
    fn a_new_record_does_not_clear_a_cleared_badge() {
        // The map is updated in place instead of rebuilt, so a pass that gains a
        // record must still keep the "read so far" figure of the workers that
        // stayed. Rebuilding the map got this right by accident; the in-place
        // path has to prune only the names that actually left.
        let mut app = filter_app(vec![worker_named("alpha", "running")]);
        absorb_feed(&mut app, &[feed_of("alpha", 5)]);
        mark_viewed(&mut app, "alpha");
        assert_eq!(unread_for(&app, "alpha"), 0);
        absorb_feed(&mut app, &[feed_of("alpha", 5), feed_of("beta", 2)]);
        assert_eq!(unread_for(&app, "alpha"), 0, "alpha's figure was re-read");
        assert_eq!(unread_for(&app, "beta"), 2, "a new record is unread");
    }

    /// A pane row that is short leaves the previous frame's tail on screen;
    /// one that is long wraps, and the following row's cursor move then lands
    /// on top of the wrapped remnant. Both read as graphical garbage, so every
    /// composed row must be exactly the frame width.
    fn assert_rows_exact(app: &App, label: &str, width: usize, height: usize) {
        let frame = compose(app, width, height);
        let mut bad = Vec::new();
        for row in 0..height {
            let plain = strip_escapes(frame.row(row));
            let got = display_width(&plain);
            if got != width {
                bad.push(format!("row {row} is {got}, want {width}: {plain:?}"));
            }
            // A control character counts zero columns but still acts on the
            // terminal: a tab jumps to the next 8-column stop and a `\r`
            // returns the cursor to column 0, both of which overflow or
            // overwrite the row after the width check has passed.
            if let Some(ch) = plain.chars().find(|c| c.is_control() && *c != '\n') {
                bad.push(format!(
                    "row {row} holds control {:#x}: {plain:?}",
                    ch as u32
                ));
            }
        }
        assert!(
            bad.is_empty(),
            "{label} at {width}x{height}: {}",
            bad.join("\n")
        );
    }

    #[test]
    fn every_row_is_exactly_the_frame_width() {
        // One worker per hostile shape: wide CJK, an emoji, a tab and a
        // combining accent in the name, and the same again in the task.
        let mut wide = worker_named("中文 name 🚀 tab\there", "error");
        // Tabs, a bare `\r`, a vertical tab, a form feed and a CSI that the
        // sanitizer has to strip: each of them moves the cursor in ways column
        // arithmetic cannot predict, so none may survive into a row.
        wide.task = "task 中文 🚀 tab\there \r vt\x0bff\x0c csi\x1b[2J e\u{301} accent"
            .into();
        wide.harness = "héllo".into();
        // Clusters whose rendered width differs from the sum of their code
        // points: a VS16 emoji, a ZWJ family and a flag pair.
        wide.objective = "❤️ 👨‍👩 🇫🇷".into();
        let mut browse = filter_app(vec![worker_named("alpha", "running"), wide]);
        browse.toast = Some(("a fairly long warning message for the toast".to_string(), 0));
        // A badge rides in the same row as the name and the right column, so
        // the fixture carries one on each row: a plain name and the hostile
        // one, which leaves the least room for both.
        browse.feed.insert("alpha".to_string(), 12);
        browse.feed.insert("中文 name 🚀 tab\there".to_string(), 1234);
        browse.preview = "output\twith a tab\rand 中文 🚀 ❤️".to_string();
        // Long enough to scroll, so the window readout sits on the head row at
        // every width and has to share it with the name, the dot and the status.
        browse.preview = (1..=120)
            .map(|n| format!("line {n} 中文 🚀 ❤️ tab\there"))
            .collect::<Vec<_>>()
            .join("\n");
        browse.preview_scroll = 40;
        let mut filtering = filter_app(vec![worker_named("alpha", "running")]);
        filtering.filtering = true;
        filtering.filter = Field::new("alp");
        let mut applied = filter_app(vec![worker_named("alpha", "running"), worker_named("beta", "done")]);
        applied.filter = Field::new("alpha");
        let mut empty = filter_app(vec![worker_named("alpha", "running")]);
        empty.filter = Field::new("nothing-matches");
        let new_form = app_with(Screen::New(NewAgentForm::new(&Config::default())));
        let cases: Vec<(&str, App)> = vec![
            ("browse", browse),
            ("filter prompt", filtering),
            ("filter applied", applied),
            ("filter empty", empty),
            ("help", app_with(Screen::Help)),
            ("new form", new_form),
            // Confirm titles are built with `push`, the trusted path, from a
            // worker name: the dialog must survive clusters whose rendered
            // width differs from their code points.
            (
                "restart confirm",
                app_with(Screen::ConfirmRestart("中文 🚀 ❤️ 👨‍👩 🇫🇷".to_string())),
            ),
            ("kill confirm", app_with(Screen::ConfirmKill("alpha".to_string()))),
            (
                "delete confirm",
                app_with(Screen::ConfirmDelete("中文 🚀 ❤️ 👨‍👩 🇫🇷".to_string())),
            ),
        ];
        for (label, app) in &cases {
            for (width, height) in [(40, 10), (48, 12), (80, 24), (150, 40), (200, 50)] {
                assert_rows_exact(app, label, width, height);
            }
        }
    }
}

fn draw_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
    let fw = frame.width();
    let w = 60.min(width.saturating_sub(6)).max(30);
    let h = 9;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(BOLD, &format!("Close {}?", name));
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    let mut body = Line::new(iw);
    body.push(MUTED, "The tmux session is killed. History stays listed.");
    set_box_row(frame.rows_mut(), y + 3, fw, x, w, body);
    let mut actions = Line::new(iw);
    actions.push(GREEN, "y");
    actions.push(MUTED, " close   ");
    actions.push(FG, "esc");
    actions.push(MUTED, " cancel");
    set_box_row(frame.rows_mut(), y + 5, fw, x, w, actions);
}

fn draw_restart_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
    let fw = frame.width();
    let w = 68.min(width.saturating_sub(6)).max(30);
    let h = 9;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(YELLOW, "Restart ");
    title.push(BOLD, name);
    title.push(YELLOW, "?");
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    let body_lines = wrap(
        "The current tmux session is closed and the harness starts again from its task.",
        iw,
    );
    for (offset, part) in body_lines.iter().take(2).enumerate() {
        let mut body = Line::new(iw);
        body.push(MUTED, part);
        set_box_row(frame.rows_mut(), y + 3 + offset, fw, x, w, body);
    }
    let mut actions = Line::new(iw);
    actions.push(GREEN, "y");
    actions.push(MUTED, " restart   ");
    actions.push(FG, "esc");
    actions.push(MUTED, " cancel");
    set_box_row(frame.rows_mut(), y + h - 4, fw, x, w, actions);
}

fn draw_delete_confirm(frame: &mut Frame, name: &str, width: usize, height: usize) {
    let fw = frame.width();
    let w = 74.min(width.saturating_sub(6)).max(30);
    let h = 9;
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(RED, "Delete ");
    title.push(BOLD, name);
    title.push(RED, "?");
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    let body_lines = wrap(
        "Removes the record permanently. The tmux session is closed first.",
        iw,
    );
    for (offset, part) in body_lines.iter().take(2).enumerate() {
        let mut body = Line::new(iw);
        body.push(MUTED, part);
        set_box_row(frame.rows_mut(), y + 3 + offset, fw, x, w, body);
    }
    let mut actions = Line::new(iw);
    actions.push(RED, "y");
    actions.push(MUTED, " delete   ");
    actions.push(FG, "esc");
    actions.push(MUTED, " cancel");
    set_box_row(frame.rows_mut(), y + h - 4, fw, x, w, actions);
}

/// Lines the log overlay loads. `log::read_tail` runs once when the overlay
/// opens, so this is a read budget for that one call, never a per-frame one.
pub const LOG_LINES: usize = 200;

/// Rows of log text the overlay shows at once. `draw_log` sizes its box from
/// the same numbers, so a scroll key and the painter agree on the window.
pub fn log_window(app: &App) -> usize {
    let (width, height) = app.size;
    if width < 48 || height < 12 {
        return 1;
    }
    let box_h = height.saturating_sub(4).max(6);
    box_h.saturating_sub(4).max(1)
}

/// Page-step-and-clamp arithmetic shared by the preview and the log: one
/// windowful per page, applied to the stored offset after clamping it to the
/// current maximum. The clamp first matters when the capture or the log
/// shrank under a parked view (a restart, a moved worker, a grown plan),
/// which leaves the stored offset past the new end; clamping before applying
/// the step means the first key press from a stale offset moves the view
/// rather than landing beyond it.
fn clamp_scroll(offset: usize, pages: i32, window: usize, max: usize) -> usize {
    let step = window.max(1).saturating_mul(pages.unsigned_abs() as usize);
    let current = offset.min(max);
    if pages >= 0 {
        current.saturating_add(step).min(max)
    } else {
        current.saturating_sub(step)
    }
}

/// Furthest the log view can be parked from the tail.
pub fn max_log_scroll(app: &App) -> usize {
    app.log.len().saturating_sub(log_window(app))
}

/// True when the log is longer than the box, i.e. scrolling does something.
pub fn log_scrollable(app: &App) -> bool {
    max_log_scroll(app) > 0
}

/// Scroll the log by whole pages. Positive pages walk into the past.
pub fn scroll_log(app: &mut App, pages: i32) {
    app.log_scroll = clamp_scroll(app.log_scroll, pages, log_window(app), max_log_scroll(app));
}

/// Park the log on its oldest loaded line.
pub fn scroll_log_start(app: &mut App) {
    app.log_scroll = max_log_scroll(app);
}

/// Return the log to its tail: the newest line sits on the bottom row.
pub fn scroll_log_end(app: &mut App) {
    app.log_scroll = 0;
}

/// `lines 25-48 of 120`, or empty when the whole log already fits.
fn log_note(available: usize, scroll: usize, len: usize) -> String {
    if available == 0 || len <= available {
        return String::new();
    }
    let start = len.saturating_sub(available.saturating_add(scroll));
    let end = (start + available).min(len);
    format!("last {} lines  ·  {}-{} of {}", LOG_LINES, start + 1, end.max(start + 1), len)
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
    let available = h.saturating_sub(4).max(1);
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
        let mut hint = Line::new(iw);
        hint.push(FAINT, "mx writes failures and warnings here as they happen.");
        set_box_row(frame.rows_mut(), y + 3, fw, x, w, hint);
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
    set_box_row(frame.rows_mut(), y + h - 2, fw, x, w, actions);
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
        ("pgup / pgdn", "scroll the preview a page"),
        ("home / end", "oldest / newest preview line"),
        ("enter", "attach to the selected session"),
        ("/", "filter the list"),
        ("?", "this help"),
        ("L", "open the project log"),
        ("n", "new worker"),
        ("r", "restart the selected worker"),
        ("d", "mark done"),
        ("p", "pause"),
        ("x", "close the session (history stays)"),
        ("X, delete", "delete the record permanently"),
        ("q", "quit the dashboard"),
    ];
    let fw = frame.width();
    let w = 62.min(width.saturating_sub(4)).max(30);
    let h = (rows.len() + 4).min(height);
    let x = (width.saturating_sub(w)) / 2 + 1;
    let y = (height.saturating_sub(h)) / 2 + 1;
    draw_box(frame.rows_mut(), fw, x, y, w, h);
    let iw = w.saturating_sub(4);
    let mut title = Line::new(iw);
    title.push(BOLD, "keys");
    set_box_row(frame.rows_mut(), y + 1, fw, x, w, title);
    for (offset, (key, meaning)) in rows.iter().enumerate() {
        if y + 2 + offset >= y + h - 1 {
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
        set_box_row(frame.rows_mut(), y + h - 2, fw, x, w, actions);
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

fn wrap(text: &str, width: usize) -> Vec<String> {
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
        let indent_len = expanded.len() - expanded.trim_start().len();
        let indent: String = expanded
            .chars()
            .take(indent_len.min(width.saturating_sub(1)))
            .collect();
        let indent_w = display_width(&indent);
        let body = expanded[indent.len()..].trim_end();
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

pub fn handle_key(app: &mut App, key: Key) -> Option<Action> {
    let visible = app.size.0 >= 48 && app.size.1 >= 12;
    // Must match `draw_new_form`: below this the form cannot show every row.
    let form_visible = app.size.0 >= 50 && app.size.1 >= 21;
    if !visible {
        // The filter prompt must still be escapable on a tiny screen; q
        // stays a quit so a wedged dashboard can always be left.
        if app.filtering && matches!(key, Key::Esc | Key::CtrlC) {
            app.filtering = false;
            app.filter.clear_line();
        } else if matches!(key, Key::Esc | Key::CtrlC | Key::Char('q')) {
            if matches!(app.screen, Screen::Browse) {
                return Some(Action::Quit);
            }
            app.screen = Screen::Browse;
        }
        return None;
    }
    // Keystrokes edit the filter while the prompt is open; everything else in
    // Browse waits until the prompt is closed.
    if app.filtering && matches!(app.screen, Screen::Browse) {
        match key {
            Key::Enter => {
                app.filtering = false;
            }
            Key::Esc | Key::CtrlC => {
                app.filtering = false;
                app.filter.clear_line();
            }
            Key::Char(ch) => app.filter.insert(ch),
            Key::Backspace => app.filter.backspace(),
            Key::Delete => app.filter.delete(),
            Key::Left => app.filter.left(),
            Key::Right => app.filter.right(),
            Key::Home | Key::CtrlA => app.filter.home(),
            Key::End | Key::CtrlE => app.filter.end(),
            Key::CtrlU => app.filter.clear_line(),
            Key::CtrlW => app.filter.kill_word(),
            _ => {}
        }
        snap_selection(app);
        return None;
    }
    app.selected = app.selected.min(app.workers.len().saturating_sub(1));
    match &mut app.screen {
        Screen::Browse => match key {
            Key::Char('q') | Key::CtrlC => Some(Action::Quit),
            Key::Char('/') => {
                app.filtering = true;
                None
            }
            Key::Down | Key::Char('j') | Key::CtrlE => {
                move_selection(app, 1);
                None
            }
            Key::Up | Key::Char('k') | Key::CtrlA => {
                move_selection(app, -1);
                None
            }
            Key::Char('g') => {
                jump_selection(app, false);
                None
            }
            Key::Char('G') => {
                jump_selection(app, true);
                None
            }
            // Home/End walk the capture, not the list: `g`/`G` already cover
            // the two ends of the list, and once a capture is longer than the
            // pane, the ends a reader asks for are the ends of the text.
            Key::Home => {
                scroll_preview_start(app);
                None
            }
            Key::End => {
                scroll_preview_end(app);
                None
            }
            Key::PageUp => {
                scroll_preview(app, 1);
                None
            }
            Key::PageDown => {
                scroll_preview(app, -1);
                None
            }
            Key::Char('n') => {
                app.screen = Screen::New(NewAgentForm::new(&app.cfg));
                None
            }
            Key::Enter | Key::Char('o') => app
                .workers
                .get(app.selected)
                .map(|a| Action::Open(a.session.to_string())),
            Key::Char('r') => app.workers.get(app.selected).map(|a| {
                let name = a.name.to_string();
                app.screen = Screen::ConfirmRestart(name);
                Action::None
            }),
            Key::Char('d') => app
                .workers
                .get(app.selected)
                .map(|a| Action::Status(a.name.to_string(), "done".to_string())),
            Key::Char('p') => app
                .workers
                .get(app.selected)
                .map(|a| Action::Status(a.name.to_string(), "paused".to_string())),
            Key::Char('x') => app.workers.get(app.selected).map(|a| {
                let name = a.name.to_string();
                app.screen = Screen::ConfirmKill(name.clone());
                Action::None
            }),
            Key::Delete | Key::Char('X') => app.workers.get(app.selected).map(|a| {
                let name = a.name.to_string();
                app.screen = Screen::ConfirmDelete(name);
                Action::None
            }),
            Key::Char('?') => {
                app.screen = Screen::Help;
                None
            }
            // The overlay's text is read by the caller: key handling never
            // touches the disk. `Action::OpenLog` comes back already filled.
            Key::Char('L') => Some(Action::OpenLog),
            _ => None,
        },
        Screen::ConfirmKill(name) => match key {
            Key::Char('y') | Key::Char('Y') | Key::Enter => {
                let n = name.clone();
                app.screen = Screen::Browse;
                Some(Action::Kill(n))
            }
            Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
                app.screen = Screen::Browse;
                None
            }
            _ => None,
        },
        Screen::ConfirmRestart(name) => match key {
            Key::Char('y') | Key::Char('Y') | Key::Enter => {
                let n = name.clone();
                app.screen = Screen::Browse;
                Some(Action::Restart(n))
            }
            Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
                app.screen = Screen::Browse;
                None
            }
            _ => None,
        },
        Screen::ConfirmDelete(name) => match key {
            Key::Char('y') | Key::Char('Y') => {
                let n = name.clone();
                app.screen = Screen::Browse;
                Some(Action::Delete(n))
            }
            Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
                app.screen = Screen::Browse;
                None
            }
            _ => None,
        },
        Screen::New(form) => match key {
            _ if !form_visible => {
                if matches!(key, Key::Esc | Key::CtrlC) {
                    app.screen = Screen::Browse;
                }
                None
            }
            Key::Esc => {
                app.screen = Screen::Browse;
                None
            }
            Key::Tab => {
                form.focus = (form.focus + 1) % 5;
                None
            }
            Key::BackTab => {
                form.focus = (form.focus + 4) % 5;
                None
            }
            // Enter in the task field inserts a newline: tasks are often
            // multi-line. Ctrl-S creates the worker from any field.
            Key::Enter if form.focus == 3 => {
                form.task.insert('\n');
                None
            }
            Key::CtrlS | Key::Enter => {
                let name = form.name.text.trim().to_string();
                if name.is_empty() {
                    form.error = Some("Give this agent a name.".to_string());
                    form.focus = 0;
                    return None;
                }
                let Some(harness) = app.cfg.harnesses.get(form.harness_idx) else {
                    form.error = Some("No harness is configured.".to_string());
                    return None;
                };
                let harness = harness.name.clone();
                let task = form.task.text.trim().to_string();
                // Index 0 is an explicit "none": it must override
                // `general.default_sandbox`, not fall back to it.
                let sandbox = match form.sandbox_idx.checked_sub(1) {
                    Some(i) => app.cfg.sandboxes.get(i).map(|s| s.name.clone()),
                    None => Some("none".to_string()),
                };
                let tools_text = form.mx_tools.text.trim().to_string();
                let mx_tools = if tools_text.is_empty() {
                    None
                } else {
                    if let Err(e) = crate::policy::ToolPolicy::parse(&tools_text) {
                        form.error = Some(e);
                        form.focus = 4;
                        return None;
                    }
                    Some(tools_text)
                };
                if !name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                {
                    form.error = Some("Name must start with a letter or digit.".to_string());
                    form.focus = 0;
                    return None;
                }
                if app.workers.iter().any(|a| a.name.as_ref() == name.as_str()) {
                    form.error = Some(format!("A worker named `{}` already exists.", name));
                    form.focus = 0;
                    return None;
                }
                Some(Action::Spawn {
                    name,
                    harness,
                    task,
                    sandbox,
                    mx_tools,
                })
            }
            Key::Left if form.focus == 2 => {
                let n = app.cfg.sandboxes.len() + 1;
                form.sandbox_idx = (form.sandbox_idx + n - 1) % n;
                None
            }
            Key::Right if form.focus == 2 => {
                let n = app.cfg.sandboxes.len() + 1;
                form.sandbox_idx = (form.sandbox_idx + 1) % n;
                None
            }
            Key::Char('h') if form.focus == 2 => {
                let n = app.cfg.sandboxes.len() + 1;
                form.sandbox_idx = (form.sandbox_idx + n - 1) % n;
                None
            }
            Key::Char('l') if form.focus == 2 => {
                let n = app.cfg.sandboxes.len() + 1;
                form.sandbox_idx = (form.sandbox_idx + 1) % n;
                None
            }
            Key::Left if form.focus == 1 => {
                let n = app.cfg.harnesses.len();
                if n == 0 {
                    return None;
                }
                form.harness_idx = (form.harness_idx + n - 1) % n;
                None
            }
            Key::Right if form.focus == 1 => {
                let n = app.cfg.harnesses.len();
                if n == 0 {
                    return None;
                }
                form.harness_idx = (form.harness_idx + 1) % n;
                None
            }
            Key::Char('h') if form.focus == 1 => {
                let n = app.cfg.harnesses.len();
                if n == 0 {
                    return None;
                }
                form.harness_idx = (form.harness_idx + n - 1) % n;
                None
            }
            Key::Char('l') if form.focus == 1 => {
                let n = app.cfg.harnesses.len();
                if n == 0 {
                    return None;
                }
                form.harness_idx = (form.harness_idx + 1) % n;
                None
            }
            _ => {
                let field = match form.focus {
                    0 => &mut form.name,
                    3 => &mut form.task,
                    4 => &mut form.mx_tools,
                    _ => return None,
                };
                form.error = None;
                match key {
                    Key::Char(ch) => field.insert(ch),
                    Key::Backspace => field.backspace(),
                    Key::Delete => field.delete(),
                    Key::Left => field.left(),
                    Key::Right => field.right(),
                    Key::Home | Key::CtrlA => field.home(),
                    Key::End | Key::CtrlE => field.end(),
                    Key::CtrlU => field.clear_line(),
                    Key::CtrlW => field.kill_word(),
                    Key::CtrlC => {
                        app.screen = Screen::Browse;
                    }
                    _ => {}
                }
                None
            }
        },
        Screen::Log => match key {
            // The same dismiss keys as the help box: none of them may quit.
            Key::Char('L') | Key::Char('q') | Key::Esc | Key::CtrlC => {
                app.screen = Screen::Browse;
                app.log.clear();
                app.log_scroll = 0;
                None
            }
            Key::PageUp => {
                scroll_log(app, 1);
                None
            }
            Key::PageDown => {
                scroll_log(app, -1);
                None
            }
            Key::Home => {
                scroll_log_start(app);
                None
            }
            Key::End => {
                scroll_log_end(app);
                None
            }
            _ => None,
        },
        Screen::Help => match key {
            // Any of the dismiss keys closes the overlay; none of them may
            // quit the dashboard.
            Key::Char('?') | Key::Char('q') | Key::Esc | Key::CtrlC => {
                app.screen = Screen::Browse;
                None
            }
            _ => None,
        },
    }
}

pub enum Action {
    None,
    Quit,
    Open(String),
    Spawn {
        name: String,
        harness: String,
        task: String,
        sandbox: Option<String>,
        mx_tools: Option<String>,
    },
    Restart(String),
    Kill(String),
    Delete(String),
    Status(String, String),
    /// Read `.multiplexeur/mx.log` once and show it in the overlay. The read
    /// lives outside the tui module: key handling never touches the disk.
    OpenLog,
}
