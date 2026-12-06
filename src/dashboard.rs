//! The interactive dashboard: the refresh thread, the draw loop and the
//! action handler. Kept apart from `main::run` and from the `tui` painter
//! so each file stays under one concern.

use crate::config::Config;
use crate::log;
use crate::registry::{self, Worker};
use crate::term::{KeyParser, Terminal};
use crate::tmux::{self, Tmux};
use crate::tui::{self, Action, App, Screen};
use crate::util::{now_secs, sanitize_terminal_text};
use crate::worker::{self, SpawnRequest};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Status refresh shared by `list` and the dashboard. `cfg` is `None` when
/// the project has no Prime worker, so a broken config must not hide the
/// registry; refresh staples the status channels first, which needs
/// the real root rather than the config.
pub(crate) fn refresh_statuses(
    root: &Path,
    cfg: Option<&Config>,
    workers: &mut [Worker],
    complete: bool,
) -> (Option<String>, std::collections::HashMap<String, u64>) {
    worker::refresh_statuses(root, cfg, workers, complete)
}

pub(crate) fn run_tui(root: PathBuf, cfg: Config, tmux: Tmux) -> Result<i32, String> {
    if !tmux.available() {
        return Err("tmux is required but was not found in PATH".to_string());
    }
    let (mut app, restore_note, warning) = bootstrap(&root, cfg.clone(), &tmux)?;
    let mut terminal = Terminal::new()?;
    let mut parser = KeyParser::default();
    bind_return_key(&mut app, &tmux);
    if let Some(note) = restore_note {
        app.toast = Some((note, now_secs()));
    }
    if let Some(warning) = warning {
        app.toast = Some((warning, now_secs()));
    }
    let refresh = RefreshThread::start(root.clone(), app.cfg.clone());
    // Panel plugins run on their own thread: the cache is what keeps that to
    // one process per plugin per interval, and the thread is what keeps a
    // hanging plugin off the draw loop. The loop only ever reads `app.panels`.
    let panels = PanelThread::start(root.clone(), app.cfg.plugins.clone());
    let mut tick = LoopState::new(now_secs());
    // The body is a closure only so `?` still returns the loop's error to the
    // teardown below instead of skipping it.
    let result = (|| -> Result<i32, String> {
        loop {
            if app.quit {
                break Ok(0);
            }
            tick.now = now_secs();
            // Ask the panel thread to refresh only when a frame is due anyway:
            // an idle tick must not re-fork every panel plugin just because the
            // loop woke up. The thread coalesces, so a request that piles up
            // behind a slow panel is dropped, never queued.
            if tick.dirty || tick.refresh_due() {
                panels.request();
            }
            // Absorb whatever the panel thread has produced. The paint path
            // only ever reads `app.panels`, so a hanging plugin can no longer
            // stall the draw loop.
            if panels.drain(&mut app) {
                // A panel that changed is a frame input like any other: the
                // compose is skipped on an idle tick, so mark it here.
                tick.dirty = true;
            }
            resize(&mut terminal, &mut app, &mut tick)?;
            expire_toast(&mut app, &mut tick);
            refresh.drain(&mut app, &mut tick);
            refresh.maybe_request(&mut tick);
            if tick.dirty {
                draw(&mut terminal, &app, &mut tick)?;
            }
            wait_for_input(&terminal, &app, &tick);
            let bytes = terminal.read_input();
            if !bytes.is_empty() {
                if bytes == b"\x03" {
                    app.quit = true;
                    continue;
                }
                for key in parser.push(&bytes) {
                    let replaced = dispatch_key(&mut app, &root, &tmux, &mut terminal, key)?;
                    if replaced {
                        tick.held_pass = 0;
                    }
                    // A key means the user is here: never sit on a backed-off
                    // idle.
                    tick.idle_passes = 0;
                    tick.dirty = true;
                }
            }
        }
    })();
    // Dropping the refresh and panel handles ends their helpers' `recv`, so the
    // threads exit before the terminal is restored.
    drop(refresh);
    drop(panels);
    terminal.leave_raw();
    result
}

/// Everything the loop carries between ticks: the geometry and paint cache it
/// keeps for the diff, the refresh cadence, and the generation of the worker
/// list currently in `app`. Kept out of `App` because it is loop bookkeeping,
/// not dashboard state.
struct LoopState {
    /// Last geometry handed to the painter, and the frame it produced.
    size: (usize, usize),
    painted: Option<tui::Frame>,
    last_screen: u8,
    dirty: bool,
    refreshing: bool,
    /// One-shot guard: a dead refresh thread is logged once per incident, not
    /// once per frame. Reset when a new pass is launched.
    refresh_failed_logged: bool,
    last_refresh: Instant,
    /// One clock reading per tick, shared by the toast deadline and the wait
    /// computation so neither calls `now_secs` again.
    now: u64,
    /// Passes that came back byte-identical in a row; the idle refresh backs
    /// off while this climbs and snaps back on the first change.
    idle_passes: u32,
    /// Generation of the list in `app.workers`; 0 means "read at an unknown
    /// generation", so the refresher must parse instead of recycling.
    held_pass: u32,
    /// Compose buffer reused across frames so the paint path does not
    /// reallocate every tick. Cleared before each paint.
    out: String,
}

impl LoopState {
    fn new(now: u64) -> Self {
        Self {
            size: (0, 0),
            painted: None,
            last_screen: u8::MAX,
            dirty: true,
            refreshing: false,
            refresh_failed_logged: false,
            // The timer starts long expired so the first tick refreshes
            // without waiting out a full period.
            last_refresh: Instant::now() - Duration::from_secs(10),
            now,
            idle_passes: 0,
            held_pass: 0,
            out: String::with_capacity(256),
        }
    }

    fn refresh_due(&self) -> bool {
        self.last_refresh.elapsed() >= REFRESH_PERIOD
    }

    /// How long the next pass waits. Two identical passes in a row mean the
    /// screen is idle, so the registry is re-read less often; the cap keeps
    /// status and approval latency bounded and any change resets the count.
    fn refresh_period(&self) -> Duration {
        match self.idle_passes {
            0 | 1 => REFRESH_PERIOD,
            2 => IDLE_REFRESH_PERIOD,
            _ => MAX_IDLE_REFRESH_PERIOD,
        }
    }
}

/// How often the registry is re-read.
const REFRESH_PERIOD: Duration = Duration::from_secs(2);

/// The backed-off registry cadence once passes stop changing anything, and the
/// cap it settles at. Two passes are needed to trust the idle, so status and
/// approval latency stays at the 2 s figure until then.
const IDLE_REFRESH_PERIOD: Duration = Duration::from_secs(10);
const MAX_IDLE_REFRESH_PERIOD: Duration = Duration::from_secs(30);


/// One worker's latest structured result, as the SELECTED dashboard row shows
/// it: a status glyph plus a clipped one-line summary and artifact pointer.
///
/// Produced by the refresh thread only (see [`RefreshThread::start`]), so the
/// draw path never touches the filesystem, and clipped there, so it never
/// measures or trims. Every field is small and `Clone`, so absorbing a pass
/// allocates only for a worker whose result actually changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultHead {
    pub ok: bool,
    pub summary: Box<str>,
    pub artifact: Box<str>,
}

/// Cap on the bytes one result read touches: the last 4 KiB of an outbox is
/// several hundred records, so a pass never walks a worker's history for this.
const RESULT_TAIL_CAP: u64 = 4 << 10;
/// Column budget for the summary and the artifact pointer on the row sub-line.
const RESULT_SUMMARY_COLS: usize = 80;
const RESULT_ARTIFACT_COLS: usize = 40;

/// Read the last `kind="result"` line of `path` without walking the file.
///
/// The caller has already established that the outbox grew this pass, so this
/// runs at most once per worker per pass that appended a line, and never on an
/// idle pass. A tail that does not parse yields `None`: a worker mx does not
/// own, or a record it cannot read, must never block or clear the row.
fn read_result_head(path: &Path) -> Option<ResultHead> {
    // A worker controls its own outbox. If it swapped OUTBOX.jsonl for a FIFO
    // (or a symlink to /dev/zero) between the scan and this read, opening it
    // would block the refresh thread forever. Only the regular file mx's own
    // writer appends to is read.
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let len = meta.len();
    let start = len.saturating_sub(RESULT_TAIL_CAP);
    let mut file = fs::File::open(path).ok()?;
    use std::io::{Read as _, Seek as _, SeekFrom};
    use std::fs;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::with_capacity((len - start) as usize);
    file.take(len - start).read_to_end(&mut tail).ok()?;
    // A tail that begins mid-record would parse as garbage; drop that first
    // fragment unless the read reached the head of the file.
    let text = match tail.iter().position(|b| *b == b'\n') {
        Some(i) if start > 0 => &tail[i + 1..],
        _ => &tail[..],
    };
    let text = String::from_utf8_lossy(text);
    for line in text.lines().rev() {
        let Ok(registry::Json::Object(fields)) = registry::Json::parse(line) else {
            continue;
        };
        let field = |key: &str| {
            fields
                .iter()
                .find(|(k, _)| k == key)
                .and_then(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        if field("kind") != "result" {
            continue;
        }
        // `ok` is written as a JSON bool, not a string.
        let ok = fields
            .iter()
            .find(|(k, _)| k == "ok")
            .and_then(|(_, v)| v.as_bool())
            .unwrap_or(false);
        // --artifact is repeatable: keep every pointer, joined, so the row
        // reflects all of them before the column clip trims the tail. This is
        // the same single read pass, so it adds no per-frame IO.
        let artifact = fields
            .iter()
            .find(|(k, _)| k == "artifact")
            .and_then(|(_, v)| v.as_array_strings())
            .map(|paths| paths.join(", "))
            .unwrap_or_default();
        return Some(ResultHead {
            ok,
            summary: crate::util::clip(field("summary"), RESULT_SUMMARY_COLS).into_boxed_str(),
            artifact: crate::util::clip(&artifact, RESULT_ARTIFACT_COLS).into_boxed_str(),
        });
    }
    None
}

/// Build the initial `App`: config, restore note, worker list and the status
/// warning that goes with it. The notes are returned rather than stuffed into
/// the toast here because the terminal is not up yet and the toast clock only
/// starts once it is.
fn bootstrap(
    root: &Path,
    cfg: Config,
    tmux: &Tmux,
) -> Result<(App, Option<String>, Option<String>), String> {
    // After a reboot the tmux server is empty but the state directory is not.
    let restore_note = if cfg.general.restore_on_start {
        match worker::restore(root, &cfg) {
            Ok(items) if !items.is_empty() => {
                let failed = items.iter().filter(|i| i.result.is_err()).count();
                Some(if failed == 0 {
                    format!("restored {} worker(s)", items.len())
                } else {
                    format!(
                        "restored {} worker(s), {} failed",
                        items.len() - failed,
                        failed
                    )
                })
            }
            Ok(_) => None,
            Err(e) => Some(format!("restore failed: {}", e)),
        }
    } else {
        None
    };
    let mut workers = registry::list(root)?;
    let (warning, activity) = refresh_statuses(root, Some(&cfg), &mut workers, true);
    let orchestrator = worker::orchestrator_session_for_tui(tmux, root);
    let mut app = App {
        root: root.to_path_buf(),
        cfg,
        workers,
        selected: 0,
        screen: Screen::Browse,
        pane_activity: activity,
        toast: None,
        orchestrator,
        quit: false,
        size: (0, 0),
        filter: crate::tui::Field::new(""),
        filtering: false,
        log: Vec::new(),
        log_scroll: 0,
        feed: std::collections::HashMap::new(),
        seen: std::collections::HashMap::new(),
        results: std::collections::HashMap::new(),
        panels: Vec::new(),
        input: false,
        tree_index: std::collections::HashMap::new(),
        tree_last_child: Vec::new(),
        objective_count: 0,
    };
    // Seed the tree cache so the first frame does not rebuild it per compose.
    tui::rebuild_tree_cache(&mut app);
    Ok((app, restore_note, warning))
}

/// Bind the return key, if the user asked for one and we are inside tmux. A
/// failure is a toast, never fatal: the dashboard is still usable.
fn bind_return_key(app: &mut App, tmux: &Tmux) {
    let return_key = app.cfg.general.return_key.trim().to_string();
    if return_key.is_empty() || !tmux::inside_tmux() {
        return;
    }
    if let Err(e) = tmux.bind_return_key(&return_key, &app.orchestrator) {
        app.toast = Some((format!("return key not bound: {}", e), now_secs()));
    }
}

/// What the UI asks the helper thread to do.
enum Msg {
    /// Re-read the registry and sweep tmux.
    Pass,
}

/// What the helper sends back.
enum Outcome {
    Pass(Result<tui::Refresh, String>),
}

/// The refresh helper: one thread that owns the registry scan and the tmux
/// sweep, so the draw loop never blocks on either of them.
struct RefreshThread {
    request_tx: Option<std::sync::mpsc::Sender<Msg>>,
    recycle_tx: Option<std::sync::mpsc::SyncSender<registry::Listing>>,
    result_rx: std::sync::mpsc::Receiver<Outcome>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RefreshThread {
    fn start(root: PathBuf, cfg: Config) -> Self {
        // The registry scan and the tmux sweep take tens of milliseconds and used
        // to run inline, stalling input and painting while they did. A helper
        // thread owns them now: the dashboard asks for a refresh and keeps drawing
        // whatever it already has until the answer arrives.
        //
        // One arena, taken before that thread exists: the parse scratch is the only
        // reason a second arena would ever hold pages, and limiting it here keeps
        // the resident set at the single-threaded figure.
        crate::util::limit_malloc_arenas();
        let (request_tx, request_rx) = std::sync::mpsc::channel::<Msg>();
        // The dashboard hands its previous list back after swapping in a new one,
        // so the next pass can move the records nobody touched instead of reading
        // and parsing them again. The channel is bounded and drained with
        // `try_send`: a stale list is worthless, never a reason to block the UI.
        //
        // The cost is resident memory, and measured: between two refreshes two
        // full record lists are alive, which at 2000 workers is about 1 MB of
        // struct bytes, plus the 192 kB stat memo it feeds in registry.rs. The
        // memo and the boxed record text saved more than the second list costs:
        // measured against a dashboard without any of it (main), this one sits
        // 0.5-1.2 MB lower at 1000 and 2000 records despite the extra list. What
        // it buys is a steady-state pass that parses zero records.
        let (recycle_tx, recycle_rx) = std::sync::mpsc::sync_channel::<registry::Listing>(1);
        let (result_tx, result_rx) = std::sync::mpsc::channel::<Outcome>();
        let handle = {
            let root = root.clone();
            std::thread::spawn(move || {
                let mut previous: Option<registry::Listing> = None;
                // Line counts memo, kept here so a pass stats each channel and
                // reads only the bytes appended since the previous one.
                let mut counter = crate::feed::Counter::default();
                while request_rx.recv().is_ok() {
                    // Keep only the newest handed-back list; anything older is
                    // already superseded.
                    while let Ok(list) = recycle_rx.try_recv() {
                        previous = Some(list);
                    }
                    // The parse scratch for a large registry would otherwise stay
                    // resident in this thread's malloc arena between passes.
                    let outcome =
                        registry::list_snapshot(&root, previous.take()).map(|mut listing| {
                            let (warning, activity) =
                                refresh_statuses(&root, Some(&cfg), &mut listing.workers, true);
                            let feed = counter.scan(&root, &listing.workers);
                            // The one read that is not a count: the last
                            // `kind="result"` line of each outbox that grew this
                            // pass, capped at 4 KiB. Growth comes from the
                            // counts the scan just took (`Feed::grew`), so an
                            // idle pass reads nothing and pays no syscall beyond
                            // the stats. The feed is built in worker order, so
                            // the zip pairs each worker with its own entry in
                            // one pass instead of a scan per worker.
                            let results = listing
                                .workers
                                .iter()
                                .zip(feed.iter())
                                .filter(|(_, entry)| entry.grew)
                                .filter_map(|(worker, _)| {
                                    read_result_head(&crate::inbox::outbox_path(worker))
                                        .map(|head| (worker.name.to_string(), head))
                                })
                                .collect();
                            tui::Refresh {
                                pass: listing.pass,
                                workers: listing.workers,
                                warning,
                                feed,
                                activity,
                                results,
                            }
                        });
                    crate::util::release_free_memory();
                    if result_tx.send(Outcome::Pass(outcome)).is_err() {
                        break;
                    }
                    // Coalesce whatever piled up while this pass ran: a pass
                    // already superseded by a newer request is dropped here.
                    while request_rx.try_recv().is_ok() {}
                }
            })
        };
        Self {
            request_tx: Some(request_tx),
            recycle_tx: Some(recycle_tx),
            result_rx,
            handle: Some(handle),
        }
    }

    /// Ask for a pass if the period elapsed and none is already in flight.
    fn maybe_request(&self, tick: &mut LoopState) {
        if tick.refreshing || tick.last_refresh.elapsed() < tick.refresh_period() {
            return;
        }
        let sent = self
            .request_tx
            .as_ref()
            .map(|tx| tx.send(Msg::Pass).is_ok())
            .unwrap_or(false);
        if sent {
            tick.refreshing = true;
            // A fresh pass is in flight: the next dead-thread report, if any,
            // is a new incident worth logging.
            tick.refresh_failed_logged = false;
        }
        tick.last_refresh = Instant::now();
    }

    /// Apply every answer waiting on the channel.
    fn drain(&self, app: &mut App, tick: &mut LoopState) {
        let held_pass = &mut tick.held_pass;
        let recycle = self.recycle_tx.as_ref();
        let dirty = &mut tick.dirty;
        while let Ok(outcome) = self.result_rx.try_recv() {
            match outcome {
                Outcome::Pass(outcome) => {
                    // A pass means no pass is in flight any more.
                    tick.refreshing = false;
                    match outcome {
                        Ok(refresh) => {
                            if let Some(warning) = refresh.warning {
                                log::warning("dashboard", &warning);
                                app.toast = Some((warning, now_secs()));
                            }
                            // Hand the outgoing list to the refresher: it reuses
                            // every record whose file it has not touched, so a
                            // steady-state refresh allocates no worker strings.
                            let old = std::mem::replace(&mut app.workers, refresh.workers);
                            // Judged before the handoff below moves `old` into
                            // the recycle channel: a pass that changed nothing
                            // is one more reason to believe the screen is idle.
                            let unchanged = app.workers.len() == old.len()
                                && app
                                    .workers
                                    .iter()
                                    .zip(old.iter())
                                    .all(|(a, b)| {
                                        a.name == b.name
                                            && a.status == b.status
                                            && a.updated == b.updated
                                    });
                            if !old.is_empty() {
                                if let Some(recycle) = recycle {
                                    let _ = recycle.try_send(registry::Listing {
                                        pass: *held_pass,
                                        workers: old,
                                    });
                                }
                            }
                            *held_pass = refresh.pass;
                            app.pane_activity = refresh.activity;
                            // Counts arrive with the list they describe: a
                            // badge is a subtraction between these two maps,
                            // done at paint time, so nothing here touches the
                            // filesystem.
                            tui::absorb_feed(app, &refresh.feed);
                            // The list changed generation: rebuild the memoized
                            // tree index and objective count once here, so every
                            // compose until the next pass reuses them.
                            tui::rebuild_tree_cache(app);
                            // The selected row's result line: one lookup per
                            // frame, no filesystem access on the draw path.
                            app.results = refresh.results.into_iter().collect();
                            // The first change snaps the cadence back to the
                            // 2 s figure.
                            tick.idle_passes = if unchanged {
                                tick.idle_passes.saturating_add(1)
                            } else {
                                0
                            };
                        }
                        Err(e) => {
                            log::error("dashboard refresh", &e);
                            app.toast = Some((e, now_secs()));
                        }
                    }
                }
            }
            *dirty = true;
        }
        // The channel is empty now. If it is also disconnected, the refresh
        // thread is gone — it panicked mid-pass. Left alone, `refreshing` stays
        // true forever, no new pass is ever requested, and the dashboard
        // silently freezes on its last list. Log it and clear the flag so the
        // next tick asks for a fresh pass.
        if matches!(
            self.result_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ) {
            if !tick.refresh_failed_logged {
                log::error("dashboard refresh", "refresh thread stopped unexpectedly");
                tick.refresh_failed_logged = true;
            }
            tick.refreshing = false;
        }
    }
}

impl Drop for RefreshThread {
    fn drop(&mut self) {
        // Drop the senders *before* joining: the helper's `recv()` only ends
        // when every `request_tx` clone is gone, and the fields are not dropped
        // until after `drop()` returns. Joining first deadlocked the dashboard
        // on quit — the thread slept in `recv()` while the UI slept in `join()`,
        // so `q` froze instead of leaving.
        self.request_tx.take();
        self.recycle_tx.take();
        if let Some(handle) = self.handle.take() {
            if let Err(e) = handle.join() {
                log::error("dashboard refresh", &format!("refresh thread panicked: {e:?}"));
            }
        }
    }
}

/// What the UI asks the panel helper to do.
struct PanelMsg;

/// The panel helper: one thread that owns the [`crate::plugin::PanelCache`] and
/// runs the panel plugins, so the draw loop never blocks on one that hangs.
///
/// This is the same shape as [`RefreshThread`]: the dashboard asks for a
/// refresh and keeps drawing the panels it already has until the answer
/// arrives. The cache and the per-plugin interval are unchanged, so the visible
/// behaviour is identical — a panel is still run at most once per interval, and
/// a plugin that is not due is never re-forked. The only difference is *where*
/// `run_panel` runs: on this thread, never on the paint path.
struct PanelThread {
    request_tx: Option<std::sync::mpsc::Sender<PanelMsg>>,
    result_rx: std::sync::mpsc::Receiver<Vec<crate::plugin::PanelData>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PanelThread {
    fn start(root: PathBuf, plugins: crate::plugin::Registry) -> Self {
        let (request_tx, request_rx) = std::sync::mpsc::channel::<PanelMsg>();
        let (result_tx, result_rx) = std::sync::mpsc::channel::<Vec<crate::plugin::PanelData>>();
        let handle = std::thread::spawn(move || {
            let mut panels = crate::plugin::PanelCache::default();
            while request_rx.recv().is_ok() {
                panels.refresh(&root, &plugins);
                // Send the cache back so the loop can absorb it. A send error
                // means the dashboard is gone: stop.
                if result_tx.send(panels.data().to_vec()).is_err() {
                    break;
                }
                // Coalesce whatever piled up while this refresh ran: a request
                // already superseded by a newer one is dropped here, so a slow
                // panel never builds a backlog the loop has to drain.
                while request_rx.try_recv().is_ok() {}
            }
        });
        Self {
            request_tx: Some(request_tx),
            result_rx,
            handle: Some(handle),
        }
    }

    /// Ask for a refresh. The helper coalesces, so this never blocks.
    fn request(&self) {
        let _ = self.request_tx.as_ref().map(|tx| tx.send(PanelMsg));
    }

    /// Apply every answer waiting on the channel. Returns whether any panel
    /// actually changed, so the caller can mark the frame due.
    fn drain(&self, app: &mut App) -> bool {
        let mut changed = false;
        while let Ok(data) = self.result_rx.try_recv() {
            if app.panels.len() != data.len()
                || app.panels.iter().zip(data.iter()).any(|(a, b)| a != b)
            {
                app.panels = data;
                changed = true;
            }
        }
        changed
    }
}

impl Drop for PanelThread {
    fn drop(&mut self) {
        // Same ordering as `RefreshThread`: drop the sender first so the
        // helper's `recv()` ends, then join.
        self.request_tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Poll the window size and repaint from scratch when it moved. A frame
/// composed for the old geometry says nothing about the cells the terminal
/// still shows, so the cache is dropped and the screen cleared.
fn resize(terminal: &mut Terminal, app: &mut App, tick: &mut LoopState) -> Result<(), String> {
    // The window size is an ioctl, not a fork: safe to poll every tick.
    let size = terminal.size();
    if size == tick.size {
        return Ok(());
    }
    tick.size = size;
    app.size = size;
    terminal
        .clear_screen()
        .map_err(|e| format!("cannot clear: {}", e))?;
    tick.painted = None;
    tick.dirty = true;
    Ok(())
}

/// Drop the toast once it is well past its deadline. It goes first because a
/// lingering toast keeps re-triggering the refresh path.
fn expire_toast(app: &mut App, tick: &mut LoopState) {
    if let Some((_, until)) = app.toast.as_ref() {
        if tick.now > *until + 4 {
            app.toast = None;
            tick.dirty = true;
        }
    }
}

/// Compose and paint a frame, diffing against the cached one. An overlay
/// changes what the whole screen means, so a screen change clears and forgets
/// the cache instead of diffing.
fn draw(terminal: &mut Terminal, app: &App, tick: &mut LoopState) -> Result<(), String> {
    let size = tick.size;
    let screen = tui::screen_id(app);
    if screen != tick.last_screen {
        tick.last_screen = screen;
        terminal
            .clear_screen()
            .map_err(|e| format!("cannot clear: {}", e))?;
        tick.painted = None;
    }
    let frame = tui::compose(app, size.0, size.1);
    let out = &mut tick.out;
    out.clear();
    tui::paint(&frame, tick.painted.as_ref(), out);
    if !out.is_empty() {
        terminal
            .draw(out)
            .map_err(|e| format!("cannot draw: {}", e))?;
    }
    tick.painted = Some(frame);
    tick.dirty = false;
    Ok(())
}

/// Block until the terminal has input or the next refresh is due, instead of
/// spinning a fixed poll window. The timeout only caps how long a window
/// resize can go unnoticed; a longer one here would trade CPU for a laggy
/// resize, which is not a trade worth making — `poll` costs nothing while it
/// waits.
fn wait_for_input(terminal: &Terminal, app: &App, tick: &LoopState) {
    let refresh_in = tick
        .refresh_period()
        .saturating_sub(tick.last_refresh.elapsed());
    let mut wait = refresh_in.min(Duration::from_millis(250));
    if tick.refreshing {
        // A result may already be waiting on the channel.
        wait = wait.min(Duration::from_millis(25));
    }
    if let Some((_, until)) = app.toast.as_ref() {
        let toast_in =
            Duration::from_secs(until + 4).saturating_sub(Duration::from_secs(tick.now));
        wait = wait.min(toast_in);
    }
    if !wait.is_zero() {
        terminal.wait_readable(wait);
    }
}

/// Turn one buffered read into actions. Returns whether the action replaced
/// `app.workers`, which means the list's generation is unknown.
fn dispatch_key(
    app: &mut App,
    root: &Path,
    tmux: &Tmux,
    terminal: &mut Terminal,
    key: crate::term::Key,
) -> Result<bool, String> {
    let Some(action) = tui::handle_key(app, key) else {
        return Ok(false);
    };
    // Restart, kill, delete, status and spawn each assign a freshly read
    // `app.workers`: that list's generation is unknown here, so it must not
    // be recycled as if it came from a tagged pass.
    let replaced = matches!(
        &action,
        Action::Spawn { .. }
            | Action::Restart(_)
            | Action::Kill(_)
            | Action::Delete(_)
            | Action::Status(..)
    );
    match handle_action(app, root, tmux, terminal, action)? {
        ActionFlow::Continue => {}
        ActionFlow::Quit => app.quit = true,
    }
    Ok(replaced)
}

enum ActionFlow {
    Continue,
    Quit,
}

fn handle_action(
    app: &mut App,
    root: &Path,
    tmux: &Tmux,
    terminal: &mut Terminal,
    action: Action,
) -> Result<ActionFlow, String> {
    match action {
        Action::None => Ok(ActionFlow::Continue),
        Action::Quit => Ok(ActionFlow::Quit),
        Action::Open(session) => {
            // Resolve the worker's own socket: a session created before the
            // move to per-project servers lives on the shared one.
            let worker = app
                .workers
                .iter()
                .find(|w| w.session.as_ref() == session.as_str())
                .cloned();
            let target = worker
                .as_ref()
                .map(|w| crate::worker::tmux_for(w))
                .unwrap_or_else(|| tmux.clone());
            // The preview is gone: attaching is now the moment a worker counts
            // as read, so its unread badge clears here (keyed by record name,
            // which is what the feed and `seen` use).
            if let Some(worker) = worker.as_ref() {
                tui::mark_viewed(app, &worker.name);
            }
            if !target.session_live(&session) {
                app.toast = Some((
                    format!("{} is not running - press r to restart it", session),
                    now_secs(),
                ));
                return Ok(ActionFlow::Continue);
            }
            if tmux::inside_tmux() {
                match target.switch_client(&session) {
                    Ok(()) => return Ok(ActionFlow::Quit),
                    Err(e) => {
                        log::error("dashboard switch_client", &e);
                        app.toast = Some((format!("switch: {}", e), now_secs()));
                        return Ok(ActionFlow::Continue);
                    }
                }
            }
            terminal.suspend();
            let attached = target.attach(&session);
            terminal.resume();
            // tmux leaves its own input behind (mouse reports, a paste
            // marker). Drop it before the dashboard reads keys again, or the
            // next read turns it into commands.
            let _ = terminal.flush_pending();
            if let Err(e) = attached {
                log::error("dashboard attach", &e);
                app.toast = Some((format!("attach: {}", e), now_secs()));
            }
            Ok(ActionFlow::Continue)
        }
        Action::Spawn {
            name,
            harness,
            task,
            mx_tools,
            model,
        } => {
            match worker::spawn(
                root,
                &app.cfg,
                tmux,
                SpawnRequest {
                    name: name.clone(),
                    harness,
                    task,
                    dir: None,
                    resume: false,
                    fresh: false,
                    created: None,
                    orchestrator: None,
                    parent: None,
                    prime_session_file: None,
                    prime_session_id: None,
                    mx_tools,
                    objective: String::new(),
                    model,
                    memory_mb: None,
                    pending: false,
                    approve_timeout_secs: 0,
                    hook_args: None,
                },
            ) {
                Ok(spawned) => {
                    let warnings = spawned.warnings;
                    app.screen = Screen::Browse;
                    match registry::list(root) {
                        Ok(list) => app.workers = list,
                        Err(e) => {
                            log::error("dashboard list", &e);
                            app.toast = Some((e, now_secs()));
                        }
                    }
                    app.selected = app
                        .workers
                        .iter()
                        .position(|a| a.name.as_ref() == name.as_str())
                        .unwrap_or(0);
                    let message = if warnings.is_empty() {
                        format!("{} started", name)
                    } else {
                        format!("{} started ({})", name, warnings.join("; "))
                    };
                    app.toast = Some((message, now_secs()));
                }
                Err(e) => {
                    log::error("dashboard spawn", &e);
                    if let Screen::New(form) = &mut app.screen {
                        form.error = Some(e);
                    }
                }
            }
            Ok(ActionFlow::Continue)
        }
        Action::Restart(name) => {
            match worker::restart(root, &app.cfg, &name, false) {
                Ok(a) => app.toast = Some((format!("{} restarted", a.name), now_secs())),
                Err(e) => {
                    log::error("dashboard restart", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            match registry::list(root) {
                Ok(list) => app.workers = list,
                Err(e) => {
                    log::error("dashboard list", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            Ok(ActionFlow::Continue)
        }
        Action::Kill(name) => {
            match worker::kill(root, tmux, &name, false, false) {
                Ok(()) => app.toast = Some((format!("{} killed", name), now_secs())),
                Err(e) => {
                    log::error("dashboard kill", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            let mut list = match registry::list(root) {
                Ok(list) => list,
                Err(e) => {
                    log::error("dashboard list", &e);
                    app.toast = Some((e, now_secs()));
                    return Ok(ActionFlow::Continue);
                }
            };
            let (warning, activity) = refresh_statuses(root, Some(&app.cfg), &mut list, true);
            if let Some(warning) = warning {
                app.toast = Some((warning, now_secs()));
            }
            app.pane_activity = activity;
            app.workers = list;
            Ok(ActionFlow::Continue)
        }
        Action::Delete(name) => {
            match worker::kill(root, tmux, &name, true, false) {
                Ok(()) => app.toast = Some((format!("{} deleted", name), now_secs())),
                Err(e) => {
                    log::error("dashboard delete", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            let mut list = match registry::list(root) {
                Ok(list) => list,
                Err(e) => {
                    log::error("dashboard list", &e);
                    app.toast = Some((e, now_secs()));
                    return Ok(ActionFlow::Continue);
                }
            };
            let (warning, activity) = refresh_statuses(root, Some(&app.cfg), &mut list, true);
            if let Some(warning) = warning {
                app.toast = Some((warning, now_secs()));
            }
            app.pane_activity = activity;
            app.workers = list;
            if app.selected >= app.workers.len() && !app.workers.is_empty() {
                app.selected = app.workers.len() - 1;
            }
            Ok(ActionFlow::Continue)
        }
        Action::OpenLog => {
            // Read the tail once, here, and hand the overlay text that is
            // already sanitized: `draw_log` and the scroll keys work on a
            // `Vec<String>` and never touch the file again.
            let lines = match crate::log::candidate(root) {
                Some(path) if path.exists() => {
                    match crate::log::read_tail(&path, crate::tui::LOG_LINES) {
                        Ok(lines) => lines
                            .iter()
                            .map(|line| sanitize_terminal_text(line))
                            .collect(),
                        Err(e) => vec![format!("cannot read {}: {}", path.display(), e)],
                    }
                }
                _ => Vec::new(),
            };
            app.log = lines;
            app.log_scroll = 0;
            app.screen = Screen::Log;
            Ok(ActionFlow::Continue)
        }
        Action::Input(key) => {
            let Some(worker) = app.workers.get(app.selected).cloned() else {
                app.input = false;
                return Ok(ActionFlow::Continue);
            };
            let target = crate::worker::tmux_for(&worker);
            match target.send_key(&worker.session, key) {
                Ok(()) => {}
                Err(e) => {
                    log::error("dashboard input", &e);
                    app.toast = Some((format!("input: {}", e), now_secs()));
                    app.input = false;
                }
            }
            Ok(ActionFlow::Continue)
        }
        Action::Status(name, status) => {
            match worker::set_status(root, &name, &status) {
                Ok(_) => app.toast = Some((format!("{} {}", name, status), now_secs())),
                Err(e) => {
                    log::error("dashboard status", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            match registry::list(root) {
                Ok(list) => app.workers = list,
                Err(e) => {
                    log::error("dashboard list", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            Ok(ActionFlow::Continue)
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    // Temp dir helper, same pattern as src/log.rs:257.
    fn temp_dir(tag: &str) -> crate::util::TempRoot {
        crate::util::TempRoot::new(&format!("dash-{}", tag))
    }

    // Build one result line exactly as `submit-result` writes it.
    fn result(ok: bool, summary: &str, artifact: &[String]) -> String {
        crate::inbox::result_line(&crate::inbox::ResultLine {
            ok,
            status: if ok { "done" } else { "error" },
            summary,
            files: &[],
            blocked: "",
            artifact,
        })
    }

    #[test]
    fn selects_the_last_result_line() {
        // SELECTION: the last `kind:"result"` line wins; earlier ones and
        // non-result lines are ignored, and `ok` comes from the selected line.
        let dir = temp_dir("select");
        let path = dir.join("OUTBOX.jsonl");
        let mut buf = String::new();
        buf.push_str("{\"kind\":\"message\",\"text\":\"hi\"}\n");
        buf.push_str(&result(true, "first", &[]));
        buf.push('\n');
        buf.push_str(&result(false, "second", &[]));
        buf.push('\n');
        std::fs::write(&path, buf).unwrap();

        let h = read_result_head(&path).unwrap();
        assert_eq!(h.summary.as_ref(), "second");
        assert!(!h.ok);
    }

    #[test]
    fn ignores_a_result_older_than_the_tail_cap() {
        // CAP: a result before the last RESULT_TAIL_CAP bytes is not seen; a
        // fresh result within the window is (the cap is a window, not a miss).
        let dir = temp_dir("cap");
        let path = dir.join("OUTBOX.jsonl");
        let mut buf = String::new();
        buf.push_str(&result(true, "old", &[]));
        buf.push('\n');
        // More than 4 KiB of filler after the result, so it falls out of the
        // tail window read_result_head inspects.
        let filler_line = format!("{{\"kind\":\"message\",\"text\":\"{}\"}}\n", "x".repeat(80));
        while buf.len() < RESULT_TAIL_CAP as usize + 1024 {
            buf.push_str(&filler_line);
        }
        std::fs::write(&path, &buf).unwrap();
        assert!(read_result_head(&path).is_none());

        // Positive control: a lone recent result is seen.
        let fresh = dir.join("FRESH.jsonl");
        std::fs::write(&fresh, format!("{}\n", result(true, "fresh", &[]))).unwrap();
        let h = read_result_head(&fresh).unwrap();
        assert_eq!(h.summary.as_ref(), "fresh");
    }

    #[test]
    fn clips_summary_and_artifact_to_their_column_budgets() {
        // CLIPPING: summary and artifact are each clipped to their column
        // budget, never wider.
        let dir = temp_dir("clip");
        let path = dir.join("OUTBOX.jsonl");
        let summary = "a".repeat(200);
        let artifact = vec!["b".repeat(100)];
        std::fs::write(&path, format!("{}\n", result(true, &summary, &artifact))).unwrap();

        let h = read_result_head(&path).unwrap();
        assert_eq!(h.summary.chars().count(), RESULT_SUMMARY_COLS);
        assert_eq!(h.artifact.chars().count(), RESULT_ARTIFACT_COLS);
    }
}
