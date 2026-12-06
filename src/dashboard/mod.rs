//! The interactive dashboard: the refresh thread, the draw loop and the
//! action handler. Kept apart from `main::run` and from the `tui` painter
//! so each file stays under one concern.
//!
//! The loop itself lives here; the pieces it drives are split out:
//! [`refresh`] owns the registry-scan thread and the result-head reader,
//! [`panels`] owns the panel-plugin thread, [`draw`] owns the frame
//! pipeline, and [`actions`] turns a key into a lifecycle call.

mod actions;
mod draw;
mod panels;
mod refresh;

pub use refresh::ResultHead;

use crate::config::Config;
use crate::registry::{self, Worker};
use crate::term::{KeyParser, Terminal};
use crate::tmux::{self, Tmux};
use crate::tui::{self, App, Screen};
use crate::util::now_secs;
use crate::worker;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use actions::dispatch_key;
use draw::{draw, expire_toast, resize, wait_for_input};
use panels::PanelThread;
use refresh::RefreshThread;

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