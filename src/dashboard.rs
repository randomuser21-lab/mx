//! The interactive dashboard: the refresh thread, the draw loop and the
//! action handler. Kept apart from `main::run` and from the `tui` painter
//! so each file stays under one concern.

use crate::commands::worker_tmux;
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

/// How many lines of a worker's pane the dashboard previews. `App.preview`
/// holds the whole capture and the painter windows it, so this is the depth of
/// scrollback the dashboard offers rather than the size of one screen. 200
/// lines is ~37 kB of text at 200 columns, a third of the 600 it replaced,
/// and still covers several screens of history.
const PREVIEW_CAPTURE_LINES: usize = 200;

/// Status refresh shared by `list` and the dashboard. `cfg` is `None` when
/// the project has no Prime worker, so a broken config must not hide the
/// registry; refresh staples the sandbox status channels first, which needs
/// the real root rather than the config.
pub(crate) fn refresh_statuses(
    root: &Path,
    cfg: Option<&Config>,
    workers: &mut [Worker],
    complete: bool,
) -> (Option<String>, std::collections::HashMap<String, u64>) {
    worker::refresh_statuses(root, cfg, workers, complete)
}

pub(crate) fn run_tui(root: PathBuf, tmux: Tmux) -> Result<i32, String> {
    // A broken config must not keep the dashboard shut: `mx worker list`
    // degrades the same way, and the warning slot below already exists.
    let (cfg, config_warning) = match Config::load(&root) {
        Ok(cfg) => (cfg, None),
        Err(e) => (Config::default(), Some(format!("config ignored: {}", e))),
    };
    if !tmux.available() {
        return Err("tmux is required but was not found in PATH".to_string());
    }
    let (mut app, restore_note, warning) = bootstrap(&root, cfg, &tmux)?;
    let mut terminal = Terminal::new()?;
    let mut parser = KeyParser::default();
    bind_return_key(&mut app, &tmux);
    if let Some(note) = restore_note {
        app.toast = Some((note, now_secs()));
    }
    let warning = match (config_warning, warning) {
        (Some(config), Some(status)) => Some(format!("{}; {}", config, status)),
        (Some(warning), None) | (None, Some(warning)) => Some(warning),
        (None, None) => None,
    };
    if let Some(warning) = warning {
        app.toast = Some((warning, now_secs()));
    }
    let refresh = RefreshThread::start(root.clone(), app.cfg.clone());
    let mut tick = LoopState::new();
    // The body is a closure only so `?` still returns the loop's error to the
    // teardown below instead of skipping it.
    let result = (|| -> Result<i32, String> {
        loop {
            if app.quit {
                break Ok(0);
            }
            resize(&mut terminal, &mut app, &mut tick)?;
            expire_toast(&mut app, &mut tick);
            refresh.drain(&mut app, &mut tick);
            refresh.maybe_request(&mut tick);
            if tick.dirty || tick.refresh_due() || tick.preview_due() {
                update_preview(&mut app, &mut tick, &refresh)?;
                tick.dirty = true;
            }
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
                    tick.dirty = true;
                }
            }
        }
    })();
    // Dropping the refresh handle ends the helper's `recv`, so the thread
    // exits before the terminal is restored.
    drop(refresh);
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
    last_refresh: Instant,
    last_preview: Instant,
    /// Generation of the list in `app.workers`; 0 means "read at an unknown
    /// generation", so the refresher must parse instead of recycling.
    held_pass: u32,
}

impl LoopState {
    fn new() -> Self {
        Self {
            size: (0, 0),
            painted: None,
            last_screen: u8::MAX,
            dirty: true,
            refreshing: false,
            // Both timers start long expired so the first tick refreshes and
            // captures without waiting out a full period.
            last_refresh: Instant::now() - Duration::from_secs(10),
            last_preview: Instant::now() - Duration::from_secs(10),
            held_pass: 0,
        }
    }

    fn refresh_due(&self) -> bool {
        self.last_refresh.elapsed() >= REFRESH_PERIOD
    }

    fn preview_due(&self) -> bool {
        self.last_preview.elapsed() >= PREVIEW_PERIOD
    }
}

/// How often the registry is re-read, and how often the preview is recaptured.
const REFRESH_PERIOD: Duration = Duration::from_secs(2);
const PREVIEW_PERIOD: Duration = Duration::from_millis(3000);

/// How long a parked preview goes without a capture before one is forced.
/// `window_activity` has one-second resolution, so this must stay above it.
const PREVIEW_RESYNC: Duration = Duration::from_secs(8);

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
    let app = App {
        root: root.to_path_buf(),
        cfg,
        workers,
        selected: 0,
        screen: Screen::Browse,
        preview: String::new(),
        preview_scroll: 0,
        preview_for: String::new(),
        preview_activity: None,
        preview_activity_at: None,
        pane_activity: activity,
        preview_pending: None,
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
        input: false,
    };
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
    /// Capture one session's pane. The socket travels with the request so the
    /// helper needs no record lookup of its own.
    Preview(String, String),
}

/// What the helper sends back. A preview answer is not a pass: it carries no
/// worker list, so the UI must not treat it as a refresh.
enum Outcome {
    Pass(Result<tui::Refresh, String>),
    Preview(String, String),
}

/// The refresh helper: one thread that owns the registry scan, the tmux sweep
/// and the preview capture, so the draw loop never blocks on any of them.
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
                let mut counter = crate::feed::Counter::new();
                while let Ok(msg) = request_rx.recv() {
                    match msg {
                        Msg::Preview(socket, session) => {
                            // The capture is a fork and a tmux round trip
                            // (~30 ms, dominated by the exec): it belongs
                            // here, not on the thread that reads keys and
                            // paints. The answer carries the session so the
                            // UI can drop a reply that a newer request
                            // superseded.
                            let text = match Tmux::new(&socket).capture(&session, PREVIEW_CAPTURE_LINES)
                            {
                                Ok(raw) => sanitize_terminal_text(&raw),
                                Err(e) => format!("cannot read session: {}", e),
                            };
                            if result_tx.send(Outcome::Preview(session, text)).is_err() {
                                break;
                            }
                            continue;
                        }
                        Msg::Pass => {}
                    }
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
                            tui::Refresh {
                                pass: listing.pass,
                                workers: listing.workers,
                                warning,
                                feed,
                                activity,
                            }
                        });
                    crate::util::release_free_memory();
                    if result_tx.send(Outcome::Pass(outcome)).is_err() {
                        break;
                    }
                    // Coalesce whatever piled up while this pass ran.
                    // Coalesce whatever piled up while this pass ran, but
                    // never drop a preview request: the UI is waiting on it.
                    while let Ok(msg) = request_rx.try_recv() {
                        if let Msg::Preview(socket, session) = msg {
                            let text = match Tmux::new(&socket).capture(&session, PREVIEW_CAPTURE_LINES)
                            {
                                Ok(raw) => sanitize_terminal_text(&raw),
                                Err(e) => format!("cannot read session: {}", e),
                            };
                            if result_tx.send(Outcome::Preview(session, text)).is_err() {
                                break;
                            }
                        }
                    }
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
        if tick.refreshing || tick.last_refresh.elapsed() < REFRESH_PERIOD {
            return;
        }
        let sent = self
            .request_tx
            .as_ref()
            .map(|tx| tx.send(Msg::Pass).is_ok())
            .unwrap_or(false);
        if sent {
            tick.refreshing = true;
        }
        tick.last_refresh = Instant::now();
    }

    /// Ask the helper thread to capture one session's pane. The UI keeps the
    /// text it already has until the answer arrives, so a slow tmux never
    /// stalls a keystroke.
    fn request_preview(&self, socket: &str, session: &str) -> bool {
        self.request_tx
            .as_ref()
            .map(|tx| tx.send(Msg::Preview(socket.to_string(), session.to_string())).is_ok())
            .unwrap_or(false)
    }

    /// Apply every answer waiting on the channel.
    fn drain(&self, app: &mut App, tick: &mut LoopState) {
        let held_pass = &mut tick.held_pass;
        let recycle = self.recycle_tx.as_ref();
        let dirty = &mut tick.dirty;
        let mut applied = false;
        while let Ok(outcome) = self.result_rx.try_recv() {
            match outcome {
                Outcome::Preview(session, text) => {
                    // A reply for a request the UI no longer has (the selection
                    // moved, or a newer capture superseded it) is dropped: the
                    // text would land under the wrong worker.
                    if app.preview_pending.as_ref().is_some_and(|(s, _)| s == &session) {
                        let (_, before) = app.preview_pending.take().expect("checked above");
                        app.preview = text;
                        if app.preview_for != session {
                            app.preview_scroll = 0;
                        } else {
                            tui::after_capture(app, before);
                        }
                    }
                    *dirty = true;
                    continue;
                }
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
                            if !old.is_empty() {
                                if let Some(recycle) = recycle {
                                    let _ = recycle.try_send(registry::Listing {
                                        pass: *held_pass,
                                        workers: old,
                                    });
                                }
                            }
                            *held_pass = refresh.pass;
                            // The preview reads the selected worker's stamp
                            // from the snapshot this pass already took, so it
                            // forks no `display-message` of its own.
                            app.pane_activity = refresh.activity;
                            // Counts arrive with the list they describe: a
                            // badge is a subtraction between these two maps,
                            // done at paint time, so nothing here touches the
                            // filesystem.
                            tui::absorb_feed(app, &refresh.feed);
                        }
                        Err(e) => {
                            log::error("dashboard refresh", &e);
                            app.toast = Some((e, now_secs()));
                        }
                    }
                }
            }
            *dirty = true;
            applied = true;
        }
        // The list handed over by the refresh thread drops its predecessor
        // here, so this is where the old records' pages land. Release them
        // rather than letting the resident set track the largest list the
        // dashboard ever held.
        if applied {
            crate::util::release_free_memory();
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
        if now_secs() > *until + 4 {
            app.toast = None;
            tick.dirty = true;
        }
    }
}

/// Ask for the selected worker's pane to be recaptured when it is due or the
/// selection moved. The capture itself runs on the helper thread: this
/// function only decides and sends, so a ~30 ms tmux round trip never lands
/// between a keystroke and the frame it should paint.
fn update_preview(
    app: &mut App,
    tick: &mut LoopState,
    refresh: &RefreshThread,
) -> Result<(), String> {
    if app.selected >= app.workers.len() && !app.workers.is_empty() {
        app.selected = app.workers.len() - 1;
    }
    // A refresh can drop the selected record or move it out of the active
    // filter's shown set; keep the selection on a visible worker so the
    // preview tracks the list.
    tui::snap_selection(app);
    let Some(selected_worker) = app.workers.get(app.selected).cloned() else {
        app.preview.clear();
        tui::invalidate_preview(app);
        // With nothing selected there is no capture to wait for; leaving the
        // timer stale would keep the loop awake.
        tick.last_preview = Instant::now();
        return Ok(());
    };
    let session = selected_worker.session.clone();
    let preview_tmux = worker::tmux_for(&selected_worker);
    let retarget = app.preview_for.as_str() != &*session;
    if tick.last_preview.elapsed() < PREVIEW_PERIOD && !retarget {
        return Ok(());
    }
    // `window_activity` is tmux's own output clock: it moves when the pane
    // writes and stands still when it does not, and it reads as absent when
    // the session is gone. The refresh pass already collects it for every
    // pane in one `list-panes -a`, so the preview reads the selected
    // worker's stamp from that snapshot instead of forking `display-message`
    // once a tick. Its resolution is one second, so a pane that wrote twice
    // inside one second could still differ from the last capture: a slow
    // resync keeps the preview from staying stale.
    let activity = app.pane_activity.get(&*session).copied();
    let resync = preview_stale(app);
    match activity {
        None => {
            app.preview = format!("session {} is not running", session);
            app.preview_activity = None;
            app.preview_activity_at = None;
            app.preview_pending = None;
        }
        Some(activity) => {
            let fresh = retarget || resync || app.preview_activity != Some(activity);
            // One request in flight: a second would only queue behind the
            // first and hand back text older than the request that asked for
            // it.
            if fresh && app.preview_pending.is_none() {
                let before = tui::preview_len(app);
                // The stamp is recorded at request time so neither the change
                // detector nor the resync clock re-asks while the capture is
                // in flight.
                app.preview_activity = Some(activity);
                app.preview_activity_at = Some(Instant::now());
                if retarget {
                    app.preview_scroll = 0;
                }
                if refresh.request_preview(&preview_tmux.socket, &session) {
                    app.preview_pending = Some((session.to_string(), before));
                } else {
                    // No helper thread: keep the text already on screen
                    // rather than blocking the loop on a capture.
                    app.preview_activity_at = None;
                }
            }
        }
    }
    app.preview_for = session.to_string();
    // The preview is showing this worker, so what it has written is no longer
    // news: clear its badge the way opening an inbox does.
    tui::mark_viewed(app, &selected_worker.name);
    tick.last_preview = Instant::now();
    Ok(())
}

/// Whether the preview owes a capture even when `window_activity` did not
/// move: the first capture, or a resync long enough after the last one that a
/// pane which wrote twice inside one second cannot stay stale.
fn preview_stale(app: &App) -> bool {
    let Some(at) = app.preview_activity_at else {
        return true;
    };
    at.elapsed() >= PREVIEW_RESYNC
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
    let mut out = String::with_capacity(size.0 * 4 + 256);
    tui::paint(&frame, tick.painted.as_ref(), &mut out);
    if !out.is_empty() {
        terminal
            .draw(&out)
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
    let refresh_in = REFRESH_PERIOD.saturating_sub(tick.last_refresh.elapsed());
    let preview_in = PREVIEW_PERIOD.saturating_sub(tick.last_preview.elapsed());
    let mut wait = refresh_in.min(preview_in).min(Duration::from_millis(250));
    if tick.refreshing {
        // A result may already be waiting on the channel.
        wait = wait.min(Duration::from_millis(25));
    }
    if let Some((_, until)) = app.toast.as_ref() {
        let toast_in =
            Duration::from_secs(until + 4).saturating_sub(Duration::from_secs(now_secs()));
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
                .map(|w| worker_tmux(w, tmux))
                .unwrap_or_else(|| tmux.clone());
            if !target.session_live(&session) {
                app.toast = Some((
                    format!("{} is not running - press r to restart it", session),
                    now_secs(),
                ));
                return Ok(ActionFlow::Continue);
            }
            if tmux::inside_tmux() {
                target.switch_client(&session)?;
                return Ok(ActionFlow::Quit);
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
            sandbox,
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
                    sandbox,
                    mx_tools,
                    objective: String::new(),
                    model,
                    memory_mb: None,
                    pending: false,
                    approve_timeout_secs: 0,
                },
            ) {
                Ok(spawned) => {
                    let warnings = spawned.warnings;
                    app.screen = Screen::Browse;
                    app.workers = registry::list(root)?;
                    app.selected = app
                        .workers
                        .iter()
                        .position(|a| a.name.as_ref() == name.as_str())
                        .unwrap_or(0);
                    tui::invalidate_preview(app);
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
            app.workers = registry::list(root)?;
            tui::invalidate_preview(app);
            Ok(ActionFlow::Continue)
        }
        Action::Kill(name) => {
            match worker::kill(root, tmux, &name, false) {
                Ok(()) => app.toast = Some((format!("{} closed", name), now_secs())),
                Err(e) => {
                    log::error("dashboard kill", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            let mut list = registry::list(root)?;
            let (warning, activity) = refresh_statuses(root, Some(&app.cfg), &mut list, true);
            if let Some(warning) = warning {
                app.toast = Some((warning, now_secs()));
            }
            app.pane_activity = activity;
            app.workers = list;
            tui::invalidate_preview(app);
            Ok(ActionFlow::Continue)
        }
        Action::Delete(name) => {
            match worker::kill(root, tmux, &name, true) {
                Ok(()) => app.toast = Some((format!("{} deleted", name), now_secs())),
                Err(e) => {
                    log::error("dashboard delete", &e);
                    app.toast = Some((e, now_secs()));
                }
            }
            let mut list = registry::list(root)?;
            let (warning, activity) = refresh_statuses(root, Some(&app.cfg), &mut list, true);
            if let Some(warning) = warning {
                app.toast = Some((warning, now_secs()));
            }
            app.pane_activity = activity;
            app.workers = list;
            if app.selected >= app.workers.len() && !app.workers.is_empty() {
                app.selected = app.workers.len() - 1;
            }
            tui::invalidate_preview(app);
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
            let target = worker_tmux(&worker, tmux);
            match target.send_key(&worker.session, key) {
                Ok(()) => {
                    // Recapture on the next tick, not in 1.5 s: the reader
                    // wants to see the echo of the key they just pressed.
                    app.preview_for.clear();
                    app.preview_activity = None;
                }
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
            app.workers = registry::list(root)?;
            Ok(ActionFlow::Continue)
        }
    }
}
