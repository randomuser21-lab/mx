//! The dashboard's state, types and module map. Key handling lives in
//! [`keys`], the live filter in [`filter`], the worker tree in [`tree`], the
//! log overlay's window in [`log`], the unread-feed bookkeeping in [`state`],
//! and frame composition and painting in [`mod@paint`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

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

pub(crate) enum Screen {
    Browse,
    New(NewAgentForm),
    ConfirmRestart(String),
    ConfirmKill(String),
    ConfirmDelete(String),
    /// The `?` key map. An overlay that owns the screen, like the confirms.
    ///
    /// The table is taller than a small terminal, so the overlay carries its
    /// own scroll position: the first table row it draws. Keeping it in the
    /// variant, not in `App`, is what lets `screen_id` stay 5 at every
    /// position — scrolling is a repaint, never a screen change that clears.
    Help {
        scroll: usize,
    },
    /// The project's `mx.log`, read once when it opened: the box is a window
    /// on text that is already in memory, so nothing stats or tails the file
    /// while the overlay is up.
    Log,
}

/// The `?` overlay's table: one `(key, meaning)` pair per row, in the order
/// `handle_key`'s Browse arm binds them. Order matters: a short terminal shows
/// the top of the table first, so the keys a new reader needs first (move,
/// filter, help) come before the destructive ones, which stay last.
///
/// `src/help.rs` documents `enter, o` for attaching; the row below has to say
/// the same thing or the dashboard contradicts the manual.
pub(crate) const HELP_ROWS: [(&str, &str); 14] = [
    ("j / k, up / down", "move the selection"),
    ("g / G", "jump to the top / bottom of the list"),
    ("enter, o", "attach to the selected session"),
    ("i", "type into the session (esc stops)"),
    ("/", "filter the list (esc clears it)"),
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

/// Table rows the `?` box shows at once on a terminal `height` rows tall.
///
/// The box is the table plus five rows of chrome — top and bottom borders, the
/// title, and the action row — and it never grows past the frame. `draw_help`
/// sizes its box with the same numbers, so the scroll keys and the painter
/// cannot disagree about the window.
pub(crate) fn help_window(height: usize) -> usize {
    (HELP_ROWS.len() + 5).min(height).saturating_sub(5).max(1)
}

/// Furthest the `?` overlay can scroll: with `End` pressed, the last table row
/// (`q quit the dashboard`) sits on the box's last content row.
pub(crate) fn max_help_scroll(app: &App) -> usize {
    HELP_ROWS.len().saturating_sub(help_window(app.size.1))
}

pub(crate) struct App {
    pub(crate) root: std::path::PathBuf,
    pub(crate) cfg: Config,
    pub(crate) workers: Vec<Worker>,
    pub(crate) selected: usize,
    pub(crate) screen: Screen,
    pub(crate) toast: Option<(String, u64)>,
    pub(crate) orchestrator: String,
    pub(crate) quit: bool,
    /// Last rendered terminal size, so key handling can refuse actions on a
    /// screen that is currently not visible.
    pub(crate) size: (usize, usize),
    /// The live list filter, shared by the `/` prompt and the applied state.
    pub(crate) filter: Field,
    /// True while the `/` prompt is open and keystrokes edit `filter`.
    pub(crate) filtering: bool,
    /// The log overlay's text, sanitized when it was loaded. Empty whenever
    /// the overlay is closed, so a dismissal frees it.
    pub(crate) log: Vec<String>,
    /// How far back from the tail of `log` the overlay is parked, in lines.
    pub(crate) log_scroll: usize,
    /// Absolute line count of each worker's channels, as the refresh thread
    /// last measured them. Filled by the loop, never by `compose`.
    pub(crate) feed: HashMap<String, u64>,
    /// The count the dashboard has already shown for each worker: viewing a
    /// worker raises it to `feed`, which clears the badge.
    pub(crate) seen: HashMap<String, u64>,
    /// The latest structured result per worker, from the refresh thread. Only
    /// the SELECTED row renders it, so this is one lookup per frame.
    pub(crate) results: HashMap<String, crate::inbox::ResultHead>,
    /// Set while keystrokes go to a worker's pane instead of the dashboard:
    /// that worker's session becomes a terminal you can type into.
    pub(crate) input: Option<Typing>,
    /// Memoized tree index for `workers`, rebuilt when the list changes at
    /// refresh: the parent index, the sibling `is_last` flags, and the count
    /// of distinct non-empty objectives. Read by every `compose` in between,
    /// so the O(n) passes run once per list generation instead of once per
    /// frame.
    pub(crate) tree: TreeIndex,
    pub(crate) objective_count: usize,
}

/// Typing mode, bound to the worker it was opened on. The selection may move
/// under it (a refresh, a finished spawn); the keys must not follow.
pub(crate) struct Typing {
    /// The record as it was on entry: `same_incarnation` tells it from a
    /// successor that took the same name.
    worker: Worker,
    /// Set once a key could not be delivered. The user may still be typing, so
    /// keys are dropped, not read as commands, until Esc.
    pub(crate) stopped: bool,
}

impl Typing {
    pub(crate) fn on(worker: &Worker) -> Self {
        Typing {
            worker: worker.clone(),
            stopped: false,
        }
    }

    pub(crate) fn session(&self) -> &str {
        &self.worker.session
    }
}

pub(crate) struct Field {
    pub(crate) text: String,
    pub(crate) cursor: usize,
}

impl Field {
    pub(crate) fn new(text: &str) -> Self {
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

    /// Insert a whole pasted string at the cursor (TUI-03). The caller
    /// has already sanitized it for this field (no control characters,
    /// newlines only where the field is multi-line); this just keeps
    /// `cursor` counting characters like every other edit.
    fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            self.insert(ch);
        }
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
            .map_or(self.text.len(), |(i, _)| i)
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

pub(crate) struct NewAgentForm {
    /// Which form this is: a finished spawn may only touch the one it came from.
    pub(crate) id: u64,
    /// The spawn was sent and no key was pressed since. A form edited after it
    /// was sent holds new text, so the finished spawn must not close it.
    pub(crate) sent: bool,
    pub(crate) name: Field,
    pub(crate) task: Field,
    pub(crate) harness_idx: usize,
    /// Harness names the picker offers, computed once when the form opens so
    /// painting the form does not walk PATH on every frame.
    pub(crate) harnesses: Vec<String>,
    /// Model pinned on the harness command line, blank for its default.
    pub(crate) model: Field,
    pub(crate) focus: usize,
    pub(crate) error: Option<String>,
}

impl NewAgentForm {
    pub(crate) fn new(cfg: &Config) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let harnesses: Vec<String> = cfg.enabled_harnesses().map(|h| h.name.clone()).collect();
        NewAgentForm {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            sent: false,
            name: Field::new(""),
            task: Field::new(""),
            harness_idx: harnesses
                .iter()
                .position(|name| *name == cfg.general.default_harness)
                .unwrap_or(0),
            harnesses,
            model: Field::new(""),
            focus: 0,
            error: None,
        }
    }

    /// Open the form with the index parked on the default harness among the
    /// ones the picker actually offers (installed and enabled).
    pub(crate) fn for_app(app: &App) -> Self {
        let pickable = app.pickable_harnesses();
        let harnesses: Vec<String> = pickable.iter().map(|h| h.name.clone()).collect();
        let mut form = Self::new(&app.cfg);
        form.harness_idx = harnesses
            .iter()
            .position(|name| *name == app.cfg.general.default_harness)
            .unwrap_or(0);
        form.harnesses = harnesses;
        form
    }
}

impl App {
    /// The worker typing mode sends to, `None` once keys must be dropped: the
    /// record is gone, a successor took its name, or a send failed.
    pub(crate) fn typing_target(&self) -> Option<&Worker> {
        let typing = self.input.as_ref().filter(|typing| !typing.stopped)?;
        self.workers
            .iter()
            .find(|w| w.name == typing.worker.name && w.same_incarnation(&typing.worker))
    }

    /// Enabled harnesses whose executable is actually installed, in config
    /// order. The new-worker picker walks only these, so a harness the machine
    /// does not have is never offered.
    pub(crate) fn pickable_harnesses(&self) -> Vec<&crate::config::Harness> {
        self.cfg
            .enabled_harnesses()
            .filter(|h| crate::worker::harness_installed(h, &self.root))
            .collect()
    }
}

/// One answer from the background refresh: the worker list as the registry
/// sees it now, plus any transport warning worth showing as a toast.
pub(crate) struct Refresh {
    /// Generation of the registry pass that produced `workers`. The dashboard
    /// hands lists back to the refresher and this tells it whether a record may
    /// be reused or has to be re-read.
    pub(crate) pass: u32,
    pub(crate) workers: Vec<Worker>,
    pub(crate) warning: Option<String>,
    /// Channel line counts, measured by the refresh thread's `feed::Counter`.
    pub(crate) feed: Vec<crate::feed::Feed>,
    /// Latest structured result per worker, read by the refresh thread only for
    /// workers whose outbox grew this pass. Empty on an idle pass.
    pub(crate) results: Vec<(String, crate::inbox::ResultHead)>,
}

/// One composed screen. `rows[row]` holds the styled text of a whole terminal
/// row, already padded to the frame width and free of newlines. Composing whole
/// rows, instead of emitting an absolute cursor move for every cell, is what
/// lets the dashboard write only the lines that actually changed.
pub(crate) struct Frame {
    width: usize,
    height: usize,
    rows: Vec<String>,
}

impl Frame {
    /// Every composed row, top to bottom. The dashboard only ever needs the
    /// diff, so this exists for the frame-level tests.
    #[cfg(test)]
    pub(crate) fn rows(&self) -> &[String] {
        &self.rows
    }

    pub(crate) fn new(width: usize, height: usize) -> Frame {
        Frame {
            width,
            height,
            rows: vec![String::new(); height],
        }
    }

    /// Clear every row for a fresh composition, keeping each row's allocation.
    /// The dashboard alternates between two frames, so a repaint that changes
    /// one row keeps the capacity the standalone rows grew to once.
    pub(crate) fn reset(&mut self, width: usize, height: usize) {
        if self.rows.len() != height {
            self.rows.resize(height, String::new());
        }
        self.width = width;
        self.height = height;
        for row in &mut self.rows {
            row.clear();
        }
    }

    /// The body rows as one mutable slice, so a pane painter composes straight
    /// into the frame instead of staging a `Vec<String>` beside it.
    pub(crate) fn body_mut(&mut self, top: usize, bottom: usize) -> &mut [String] {
        let end = bottom.min(self.rows.len());
        let start = top.min(end);
        &mut self.rows[start..end]
    }

    pub(crate) fn width(&self) -> usize {
        self.width
    }

    pub(crate) fn row(&self, row: usize) -> &str {
        self.rows.get(row).map_or("", String::as_str)
    }

    /// Row storage for the overlay painters, which stamp whole rows.
    pub(crate) fn rows_mut(&mut self) -> &mut [String] {
        &mut self.rows
    }

    fn put(&mut self, row: usize, text: String) {
        if row < self.height {
            self.rows[row] = text;
        }
    }

    /// Stamp a composed line into `row`, reusing the row's own allocation.
    fn put_line(&mut self, row: usize, line: Line) {
        if let Some(slot) = self.rows.get_mut(row) {
            slot.clear();
            line.append_into("", slot);
        }
    }

    /// Stamp a blanked row (optionally backgrounded), reusing the allocation.
    fn put_blank(&mut self, row: usize, bg: &str) {
        if let Some(slot) = self.rows.get_mut(row) {
            blank_row_into(slot, self.width, bg);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    None,
    Quit,
    Open(String),
    Spawn {
        /// The [`NewAgentForm::id`] that asked for it.
        form: u64,
        name: String,
        harness: String,
        task: String,
        model: String,
    },
    Restart(String),
    Kill(String),
    Delete(String),
    Status(String, String),
    /// Read `.mx/mx.log` once and show it in the overlay. The read
    /// lives outside the tui module: key handling never touches the disk.
    OpenLog,
    /// Forward this key to the typed-into worker's pane. Only produced while
    /// `App::input` is set; the dashboard owns the tmux call.
    Input(Key),
    /// Forward a whole bracketed paste to the typed-into worker's pane as
    /// text (never key-by-key, so a pasted newline stays one paste in
    /// the pane instead of submitted fragments). Only produced while
    /// `App::input` is set; the dashboard owns the tmux call.
    InputPaste(String),
}

mod filter;
mod keys;
mod log;
mod paint;
mod state;
mod tree;

pub(crate) use filter::*;
pub(crate) use keys::*;
pub(crate) use log::*;
pub(crate) use paint::*;
pub(crate) use state::*;
pub(crate) use tree::*;

#[cfg(test)]
mod tests;
