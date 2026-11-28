use std::collections::{HashMap, HashSet};

use crate::config::Config;
use crate::registry::Worker;
use crate::term::Key;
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
    /// When that stamp was last read. The preview re-captures on a slow
    /// cadence even when the stamp is unchanged, because `window_activity`
    /// has one-second resolution.
    pub preview_activity_at: Option<std::time::Instant>,
    /// `window_activity` per session, from the refresh pass's `list-panes -a`.
    /// The preview reads the selected worker's stamp from here instead of
    /// forking `display-message` once a tick.
    pub pane_activity: std::collections::HashMap<String, u64>,
    /// A capture the helper thread is working on: the session it is for and
    /// the preview length when it was asked for, so `after_capture` can keep
    /// a parked view on the same text. `None` when nothing is in flight.
    pub preview_pending: Option<(String, usize)>,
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
    /// True while keystrokes go to the selected worker's pane instead of the
    /// dashboard: the preview becomes a terminal you can type into.
    pub input: bool,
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
    /// Model pinned on the harness command line, blank for its default.
    pub model: Field,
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
            model: Field::new(""),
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
    /// Generation of the registry pass that produced `workers`. The dashboard
    /// hands lists back to the refresher and this tells it whether a record may
    /// be reused or has to be re-read.
    pub pass: u32,
    pub workers: Vec<Worker>,
    pub warning: Option<String>,
    /// Channel line counts, measured by the refresh thread's `feed::Counter`.
    pub feed: Vec<crate::feed::Feed>,
    /// `window_activity` per session, so the preview needs no tmux call of
    /// its own.
    pub activity: std::collections::HashMap<String, u64>,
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
    let unchanged =
        app.feed.len() == feed.len() && feed.iter().all(|entry| app.feed.contains_key(&entry.name));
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

/// For each worker, the ancestor chain, whether it is the last child at each
/// level, and whether it is the last child of its own parent.
struct TreeRow {
    depth: usize,
    /// One bool per ancestor level: true when that ancestor still has a
    /// sibling after it, so its guide column must continue.
    guides: Vec<bool>,
    is_last: bool,
}

/// Case-insensitive substring test over the fields a user would search by:
/// name, harness, status and task text. One allocation per field per call is
/// fine because this only runs while a filter is active — the unfiltered
/// 1000-worker path never pays for it.
fn matches_filter(worker: &Worker, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let needle = needle.to_lowercase();
    [
        &*worker.name,
        &*worker.harness,
        &*worker.status,
        &*worker.task,
    ]
    .iter()
    .any(|field| field.to_lowercase().contains(&needle))
}

/// Indices of the workers passing the filter, in list order. `None` when no
/// filter is active, so the common path allocates nothing.
fn shown_indices(app: &App) -> Option<Vec<usize>> {
    if app.filter.text.is_empty() {
        return None;
    }
    Some(
        app.workers
            .iter()
            .enumerate()
            .filter(|(_, w)| matches_filter(w, &app.filter.text))
            .map(|(i, _)| i)
            .collect(),
    )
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

/// Forget the capture: the session the preview was taken from is gone, or the
/// record behind it changed. Clears the parked offset too, so a later capture
/// opens at the live tail instead of at an offset that meant something about
/// the previous text.
pub fn invalidate_preview(app: &mut App) {
    app.preview_for.clear();
    app.preview_activity = None;
    app.preview_activity_at = None;
    app.preview_scroll = 0;
    // A capture already in flight describes the text being forgotten; its
    // answer is dropped by the session check in `drain`.
    app.preview_pending = None;
}

/// Point the dashboard at another worker. Moving the selection is the moment
/// the preview stops being about the same text, so the parked offset resets to
/// the tail; every caller goes through here so no path can forget it.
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
    let next = if last {
        *shown.last().unwrap()
    } else {
        shown[0]
    };
    select(app, next);
}

/// Ancestry over the shown rows only. Design choice: a filtered row whose
/// parent is hidden becomes a root-level row — keeping the parent chain
/// visible would fight the filter, and a broken guide column reads worse
/// than a shallower tree.
fn tree_rows_filtered(workers: &[Worker], shown: &[usize]) -> Vec<TreeRow> {
    use std::collections::HashMap;
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(shown.len());
    for &i in shown {
        index.insert(&*workers[i].name, i);
    }
    let mut last_child = vec![true; workers.len()];
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for &i in shown.iter().rev() {
        let parent = &*workers[i].parent;
        if parent.is_empty() {
            continue;
        }
        if seen.insert(parent, i).is_some() {
            last_child[i] = false;
        }
    }
    shown
        .iter()
        .map(|&i| {
            let worker = &workers[i];
            let mut chain: Vec<usize> = Vec::new();
            let mut current = worker;
            let mut guard = 0;
            // The chain ends at the first hidden ancestor, which makes the
            // row root-level in the filtered view.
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

/// True when the preview pane shows a capture rather than a hint. A filter
/// that hides the selected worker (or matches nothing) replaces the pane with
/// help text, so there is no window to scroll.
pub fn preview_shown(app: &App) -> bool {
    let selected = app.selected.min(app.workers.len().saturating_sub(1));
    let Some(worker) = app.workers.get(selected) else {
        return false;
    };
    // Same test the shown set uses, without building it: this runs per frame
    // from the footer.
    app.filter.text.is_empty() || matches_filter(worker, &app.filter.text)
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
    preview_shown(app) && max_preview_scroll(app) > 0
}

/// Scroll the preview by whole pages. Positive pages walk into the past (the
/// PageUp direction), negative pages walk back towards the live tail.
pub fn scroll_preview(app: &mut App, pages: i32) {
    if !preview_shown(app) {
        return;
    }
    let page = preview_window(app).max(1);
    let step = page.saturating_mul(pages.unsigned_abs() as usize);
    let max = max_preview_scroll(app);
    // A capture can shrink under a parked view (the session was restarted, or
    // a worker moved and `preview_plan` grew), which leaves the stored offset
    // past the new end. Clamp before applying the step so the first key press
    // from a stale offset moves the view rather than landing beyond it.
    let current = app.preview_scroll.min(max);
    app.preview_scroll = if pages >= 0 {
        current.saturating_add(step).min(max)
    } else {
        current.saturating_sub(step)
    };
}

/// Park the view on the oldest captured line.
pub fn scroll_preview_start(app: &mut App) {
    if !preview_shown(app) {
        return;
    }
    app.preview_scroll = max_preview_scroll(app);
}

/// Return to the live tail: follow mode.
pub fn scroll_preview_end(app: &mut App) {
    if !preview_shown(app) {
        return;
    }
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
/// Lines the log overlay loads. `log::read_tail` runs once when the overlay
/// opens, so this is a read budget for that one call, never a per-frame one.
pub const LOG_LINES: usize = 200;

/// Rows of log text the overlay shows at once. `draw_log` sizes its box from
/// the same numbers, so a scroll key and the painter agree on the window. The
/// box keeps one row for its action line, hence the five.
pub fn log_window(app: &App) -> usize {
    let (width, height) = app.size;
    if width < 48 || height < 12 {
        return 1;
    }
    let box_h = height.saturating_sub(4).max(6);
    box_h.saturating_sub(5).max(1)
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
pub fn scroll_log_start(app: &mut App) {
    app.log_scroll = max_log_scroll(app);
}

/// Return the log to its tail: the newest line sits on the bottom row.
pub fn scroll_log_end(app: &mut App) {
    app.log_scroll = 0;
}

/// Smallest terminal that can show every row of the new-worker form, as
/// `draw_new_form` draws it. Key handling and the painter must agree on this:
/// routing keys to a form the painter replaced with a "terminal too small"
/// notice would let Ctrl-S or Enter spawn from a prompt nobody can see.
pub const FORM_MIN_SIZE: (usize, usize) = (50, 23);

pub fn handle_key(app: &mut App, key: Key) -> Option<Action> {
    let visible = app.size.0 >= 48 && app.size.1 >= 12;
    // The form is only drawn at or above `FORM_MIN_SIZE`; below it the painter
    // shows a notice instead, so no key may reach the form.
    let form_visible = app.size.0 >= FORM_MIN_SIZE.0 && app.size.1 >= FORM_MIN_SIZE.1;
    if !visible {
        return handle_key_tiny(app, key);
    }
    // Keystrokes edit the filter while the prompt is open; everything else in
    // Browse waits until the prompt is closed.
    if app.filtering && matches!(app.screen, Screen::Browse) {
        handle_filter_key(app, key);
        return None;
    }
    app.selected = app.selected.min(app.workers.len().saturating_sub(1));
    // Typing mode: the preview is the worker's terminal. Esc is the only key
    // the dashboard keeps, so there is always a way out; CtrlC goes to the
    // session, where it usually interrupts the running job.
    if app.input {
        if matches!(key, Key::Esc) {
            app.input = false;
            return None;
        }
        return Some(Action::Input(key));
    }
    match app.screen {
        Screen::Browse => handle_browse_key(app, key),
        Screen::ConfirmKill(ref name) => {
            let name = name.clone();
            handle_confirm_kill_key(app, &name, key)
        }
        Screen::ConfirmRestart(ref name) => {
            let name = name.clone();
            handle_confirm_restart_key(app, &name, key)
        }
        Screen::ConfirmDelete(ref name) => {
            let name = name.clone();
            handle_confirm_delete_key(app, &name, key)
        }
        Screen::New(_) => handle_new_form_key(app, key, form_visible),
        Screen::Log => handle_log_key(app, key),
        Screen::Help => handle_help_key(app, key),
    }
}

/// Keys while the dashboard is too small to draw: only the escape hatch is
/// live. The filter prompt must still be escapable on a tiny screen; q stays a
/// quit so a wedged dashboard can always be left.
fn handle_key_tiny(app: &mut App, key: Key) -> Option<Action> {
    if app.filtering && matches!(key, Key::Esc | Key::CtrlC) {
        app.filtering = false;
        app.filter.clear_line();
    } else if matches!(key, Key::Esc | Key::CtrlC | Key::Char('q')) {
        if matches!(app.screen, Screen::Browse) {
            return Some(Action::Quit);
        }
        app.screen = Screen::Browse;
    }
    None
}

/// Keystrokes that edit the filter line while the prompt is open in Browse.
fn handle_filter_key(app: &mut App, key: Key) {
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
}

/// Keys on the main Browse screen: navigation, view scrolling, worker actions
/// and the transitions into the overlays.
fn handle_browse_key(app: &mut App, key: Key) -> Option<Action> {
    match key {
        Key::Char('q') | Key::CtrlC => Some(Action::Quit),
        Key::Char('i') => {
            if app.workers.get(app.selected).is_some() {
                app.input = true;
            }
            None
        }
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
    }
}

/// Confirm-kill overlay: y confirms, the dismiss keys back out.
fn handle_confirm_kill_key(app: &mut App, name: &str, key: Key) -> Option<Action> {
    match key {
        Key::Char('y') | Key::Char('Y') | Key::Enter => {
            let n = name.to_string();
            app.screen = Screen::Browse;
            Some(Action::Kill(n))
        }
        Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
            app.screen = Screen::Browse;
            None
        }
        _ => None,
    }
}

/// Confirm-restart overlay: y confirms, the dismiss keys back out.
fn handle_confirm_restart_key(app: &mut App, name: &str, key: Key) -> Option<Action> {
    match key {
        Key::Char('y') | Key::Char('Y') | Key::Enter => {
            let n = name.to_string();
            app.screen = Screen::Browse;
            Some(Action::Restart(n))
        }
        Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
            app.screen = Screen::Browse;
            None
        }
        _ => None,
    }
}

/// Confirm-delete overlay: y confirms, the dismiss keys back out.
fn handle_confirm_delete_key(app: &mut App, name: &str, key: Key) -> Option<Action> {
    match key {
        Key::Char('y') | Key::Char('Y') => {
            let n = name.to_string();
            app.screen = Screen::Browse;
            Some(Action::Delete(n))
        }
        Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC => {
            app.screen = Screen::Browse;
            None
        }
        _ => None,
    }
}

/// Keys on the new-agent form: field focus, sandbox/harness cycling, and the
/// create action. The form lives inside `app.screen`; it is taken out for the
/// duration of the call and put back unless the key moved off the form.
fn handle_new_form_key(app: &mut App, key: Key, form_visible: bool) -> Option<Action> {
    let mut form = match std::mem::replace(&mut app.screen, Screen::Browse) {
        Screen::New(form) => form,
        other => {
            app.screen = other;
            return None;
        }
    };
    let (result, keep) = new_form_key(app, &mut form, key, form_visible);
    if keep {
        app.screen = Screen::New(form);
    }
    result
}

/// The body of the new-agent form key handling. Returns the action and whether
/// the form should stay on screen (`false` once a key has moved to Browse).
fn new_form_key(
    app: &mut App,
    form: &mut NewAgentForm,
    key: Key,
    form_visible: bool,
) -> (Option<Action>, bool) {
    match key {
        _ if !form_visible => {
            if matches!(key, Key::Esc | Key::CtrlC) {
                app.screen = Screen::Browse;
                return (None, false);
            }
            (None, true)
        }
        Key::Esc => {
            app.screen = Screen::Browse;
            (None, false)
        }
        Key::Tab => {
            form.focus = (form.focus + 1) % 6;
            (None, true)
        }
        Key::BackTab => {
            form.focus = (form.focus + 5) % 6;
            (None, true)
        }
        // Enter in the task field inserts a newline: tasks are often
        // multi-line. Ctrl-S creates the worker from any field.
        Key::Enter if form.focus == 4 => {
            form.task.insert('\n');
            (None, true)
        }
        Key::CtrlS | Key::Enter => (spawn_from_form(app, form), true),
        Key::Left if form.focus == 3 => {
            let n = app.cfg.sandboxes.len() + 1;
            form.sandbox_idx = (form.sandbox_idx + n - 1) % n;
            (None, true)
        }
        Key::Right if form.focus == 3 => {
            let n = app.cfg.sandboxes.len() + 1;
            form.sandbox_idx = (form.sandbox_idx + 1) % n;
            (None, true)
        }
        Key::Char('h') if form.focus == 3 => {
            let n = app.cfg.sandboxes.len() + 1;
            form.sandbox_idx = (form.sandbox_idx + n - 1) % n;
            (None, true)
        }
        Key::Char('l') if form.focus == 3 => {
            let n = app.cfg.sandboxes.len() + 1;
            form.sandbox_idx = (form.sandbox_idx + 1) % n;
            (None, true)
        }
        key @ (Key::Left | Key::Right | Key::Char('h') | Key::Char('l')) if form.focus == 1 => {
            let n = app.cfg.pickable_harnesses().len();
            if n > 0 {
                // Left/h go back, right/l go forward; a disabled harness
                // never appears, so the index always names a real target.
                form.harness_idx = if matches!(key, Key::Left | Key::Char('h')) {
                    (form.harness_idx + n - 1) % n
                } else {
                    (form.harness_idx + 1) % n
                };
            }
            (None, true)
        }
        _ => {
            let field = match form.focus {
                0 => &mut form.name,
                2 => &mut form.model,
                4 => &mut form.task,
                5 => &mut form.mx_tools,
                _ => return (None, true),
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
                    return (None, false);
                }
                _ => {}
            }
            (None, true)
        }
    }
}

/// Validate the new-agent form and turn it into a `Spawn` action. Field errors
/// are written back into the form and surface as no action.
fn spawn_from_form(app: &App, form: &mut NewAgentForm) -> Option<Action> {
    let name = form.name.text.trim().to_string();
    if name.is_empty() {
        form.error = Some("Give this worker a name.".to_string());
        form.focus = 0;
        return None;
    }
    let pickable = app.cfg.pickable_harnesses();
    let Some(harness) = pickable.get(form.harness_idx) else {
        form.error = Some("No harness is configured.".to_string());
        return None;
    };
    let harness = harness.name.clone();
    let task = form.task.text.trim().to_string();
    let model = form.model.text.trim().to_string();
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
            form.focus = 5;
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
        model,
    })
}

/// Keys on the log overlay: scrolling plus the dismiss keys.
fn handle_log_key(app: &mut App, key: Key) -> Option<Action> {
    match key {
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
    }
}

/// Keys on the help overlay: any dismiss key closes it, none may quit.
fn handle_help_key(app: &mut App, key: Key) -> Option<Action> {
    match key {
        Key::Char('?') | Key::Char('q') | Key::Esc | Key::CtrlC => {
            app.screen = Screen::Browse;
            None
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
        model: String,
    },
    Restart(String),
    Kill(String),
    Delete(String),
    Status(String, String),
    /// Read `.mx/mx.log` once and show it in the overlay. The read
    /// lives outside the tui module: key handling never touches the disk.
    OpenLog,
    /// Forward this key to the selected worker's pane. Only produced while
    /// `App::input` is set; the dashboard owns the tmux call.
    Input(Key),
}

mod paint;
pub(crate) use paint::*;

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
            preview_activity_at: None,
            pane_activity: std::collections::HashMap::new(),
            preview_pending: None,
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
            input: false,
        }
    }

    fn one_worker(app: &mut App) {
        app.workers.push(crate::registry::Worker {
            name: "w".into(),
            harness: "omp".into(),
            task: "build it".into(),
            dir: std::path::PathBuf::from("/tmp/project").into(),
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
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        });
    }

    #[test]
    fn typing_mode_forwards_every_key_but_escape() {
        let mut app = app_with(Screen::Browse);
        one_worker(&mut app);
        // `i` is a dashboard key until a worker is selected.
        assert_eq!(handle_key(&mut app, Key::Char('i')), None);
        assert!(app.input);
        assert_eq!(
            handle_key(&mut app, Key::Char('q')),
            Some(Action::Input(Key::Char('q')))
        );
        assert_eq!(
            handle_key(&mut app, Key::CtrlC),
            Some(Action::Input(Key::CtrlC))
        );
        assert_eq!(
            handle_key(&mut app, Key::PageUp),
            Some(Action::Input(Key::PageUp))
        );
        // Esc is the way out and never reaches the session.
        assert_eq!(handle_key(&mut app, Key::Esc), None);
        assert!(!app.input);
        assert_eq!(handle_key(&mut app, Key::Char('q')), Some(Action::Quit));
    }

    #[test]
    fn no_worker_means_no_typing_mode() {
        let mut app = app_with(Screen::Browse);
        assert_eq!(handle_key(&mut app, Key::Char('i')), None);
        assert!(!app.input);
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
        app.workers = vec![
            worker_named("alpha", "running"),
            worker_named("beta", "waiting"),
        ];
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
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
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
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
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
            model: "".into(),
            objective: "de-risk-mx".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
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
        app.preview
            .push_str("\nline 121\nline 122\nline 123\nline 124\nline 125");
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
            text.contains("line 200"),
            "the newest line must be on screen: {text}"
        );
        assert!(text.contains("of 200"), "no window readout: {text}");
        assert!(
            text.contains(&format!("{}-200 of 200", 200 - available + 1)),
            "tail window is wrong: {text}"
        );
        // Oldest lines are off screen until the view is parked there.
        assert!(
            !text.contains("line 1 "),
            "the tail shows the oldest line: {text}"
        );
        let mut parked = log_app(200, (80, 24));
        scroll_log_start(&mut parked);
        let frame = compose(&parked, 80, 24);
        let parked_text: String = (0..24)
            .map(|row| strip_escapes(frame.row(row)))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            parked_text.contains("line 1 "),
            "home does not reach the start"
        );
        assert!(parked_text.contains(&format!("1-{} of 200", available)));
    }

    #[test]
    fn the_log_overlay_dismisses_without_quitting() {
        for key in [Key::Char('L'), Key::Esc, Key::Char('q'), Key::CtrlC] {
            let mut app = log_app(20, (80, 24));
            app.quit = false;
            let action = handle_key(&mut app, key);
            assert!(action.is_none(), "{:?} returned an action", key);
            assert!(
                matches!(app.screen, Screen::Browse),
                "{:?} did not close",
                key
            );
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
            "2026-11-15T14:57:06Z error cli \x1b[2J\x1b[31mred\x1b[0m 中文 🚀 tab\there"
                .to_string(),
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
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        let mut app = app_with(Screen::Browse);
        app.workers.push(agent);
        assert!(matches!(
            handle_key(&mut app, Key::Char('X')),
            Some(Action::None)
        ));
        assert!(matches!(app.screen, Screen::ConfirmDelete(ref n) if n == "old"));
        assert!(handle_key(&mut app, Key::Esc).is_none());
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
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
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
            loopback: Vec::new(),
            devices: true,
            unshare_user: false,
            unshare_cgroup: false,
            mask_sockets: true,
            protect_repo: true,
            memory_mb: None,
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
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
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
            assert_eq!(
                sides,
                7,
                "six body rows plus the title row: {:?}",
                frame.rows()
            );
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
            loopback: Vec::new(),
            devices: true,
            unshare_user: false,
            unshare_cgroup: false,
            mask_sockets: true,
            protect_repo: true,
            memory_mb: None,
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
            Some(Action::Spawn {
                sandbox, mx_tools, ..
            }) => {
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
            let plain: Vec<String> = frame.rows().iter().map(|row| strip_escapes(row)).collect();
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
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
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
        assert!(
            shown_indices(&app).is_none(),
            "no allocation without a filter"
        );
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
        assert!(
            plain.contains("able running"),
            "running should be spelled out"
        );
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
        assert!(
            !plain.contains("+"),
            "cap applied below the boundary: {plain:?}"
        );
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
        assert!(
            !plain.contains('•'),
            "badge survived the preview: {plain:?}"
        );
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
        wide.task = "task 中文 🚀 tab\there \r vt\x0bff\x0c csi\x1b[2J e\u{301} accent".into();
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
        browse
            .feed
            .insert("中文 name 🚀 tab\there".to_string(), 1234);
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
        let mut applied = filter_app(vec![
            worker_named("alpha", "running"),
            worker_named("beta", "done"),
        ]);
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
            (
                "kill confirm",
                app_with(Screen::ConfirmKill("alpha".to_string())),
            ),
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

    #[test]
    fn a_long_name_cannot_erase_the_status_word() {
        let mut app = app_with(Screen::Browse);
        app.workers = vec![worker_named(&"n".repeat(60), "running")];
        let frame = compose(&app, 48, 12);
        let mut seen = false;
        for row in 0..12 {
            let text = strip_escapes(frame.row(row));
            if text.contains("running") {
                seen = true;
                assert!(
                    crate::util::display_width(&text) <= 48,
                    "row {row} is {} wide with the status kept: {text:?}",
                    crate::util::display_width(&text)
                );
            }
        }
        assert!(
            seen,
            "a 60-character name pushed `running` off a 48-wide row"
        );
    }
}
