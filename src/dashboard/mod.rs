//! The interactive dashboard: the refresh thread, the draw loop and the
//! action handler. Kept apart from `main::run` and from the `tui` painter
//! so each file stays under one concern.
//!
//! The loop itself lives here; the pieces it drives are split out:
//! [`refresh`] owns the registry-scan thread and the result-head reader,
//! [`draw`] owns the frame pipeline, and [`actions`] turns a key into a
//! lifecycle call.

mod actions;
mod draw;
mod refresh;

use crate::config::Config;
use crate::registry::{self, Worker};
use crate::term::{Key, KeyParser, Terminal};
use crate::tmux::{self, Tmux};
use crate::tui::{self, App, Screen};
use crate::util::now_secs;
use crate::worker;
use std::path::Path;
use std::time::{Duration, Instant};

use actions::{dispatch_key, ActionJobs};
use draw::{clamp_wait, draw, expire_toast, resize, wait_for_input};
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
) -> Option<String> {
    worker::refresh_statuses(root, cfg, workers, complete)
}

pub(crate) fn run_tui(root: &Path, cfg: &Config, tmux: &Tmux) -> Result<i32, String> {
    if !tmux.available() {
        return Err("tmux is required but was not found in PATH".to_string());
    }
    let (mut app, restore_note, warning) = bootstrap(root, cfg.clone(), tmux)?;
    let mut terminal = Terminal::new()?;
    let mut parser = KeyParser::default();
    bind_return_key(&mut app, tmux);
    if let Some(note) = restore_note {
        app.toast = Some((note, now_secs()));
    }
    if let Some(warning) = warning {
        app.toast = Some((warning, now_secs()));
    }
    let refresh = RefreshThread::start(root.to_path_buf(), app.cfg.clone());
    // Lifecycle jobs (spawn/restart/kill/...) and coalesced pane input run
    // on bounded worker threads owned by `ActionJobs` (DB-06): the loop
    // below only enqueues and drains completions, so a slow harness
    // launch never parks key handling or drawing.
    let mut jobs = ActionJobs::new();
    let mut tick = LoopState::new(now_secs());
    // The body is a closure only so `?` still returns the loop's error to the
    // teardown below instead of skipping it.
    let root = root.to_path_buf();
    let result = (|| -> Result<i32, String> {
        loop {
            if app.quit {
                break Ok(0);
            }
            tick.now = now_secs();
            resize(&mut terminal, &mut app, &mut tick)?;
            expire_toast(&mut app, &mut tick);
            refresh.drain(&mut app, &mut tick);
            // Action completions land on the same tick cadence: apply
            // them in memory, and a replaced worker list means its
            // generation is unknown here, as with an inline replacement.
            let polled = jobs.poll(&mut app);
            if polled.replaced {
                tick.held_pass = 0;
            }
            if polled.dirty {
                tick.dirty = true;
            }
            refresh.maybe_request(&mut tick);
            if tick.dirty {
                draw(&mut terminal, &app, &mut tick)?;
            }
            // While a lifecycle/input job is outstanding, wake on the
            // short busy slice instead of the normal cadence so its
            // completion (and busy-toast re-stamp) lands promptly; keys
            // are still read and handled between those wakes.
            // A held lone `ESC` gives the wait its own deadline (TUI-03):
            // the parser only resolves it when the loop calls
            // `flush_expired`, so waiting past that deadline would delay
            // `Esc` by up to the 1 s refresh cap.
            let esc_remaining = parser.esc_deadline();
            match jobs.poll_wait() {
                Some(slice) => {
                    // A job's short slice must not outlast the ESC deadline,
                    // or an `Esc` typed while a spawn runs waits for it.
                    let wait = match esc_remaining {
                        Some(esc) => slice.min(esc),
                        None => slice,
                    };
                    terminal.wait_readable(clamp_wait(wait));
                }
                None => wait_for_input(&terminal, &app, &tick, esc_remaining),
            }
            let bytes = terminal.read_input();
            // TUI-04 (minimal hook, see submit-result): a hung-up tty
            // leaves cleanly here (teardown below + `Drop` restore the
            // terminal) instead of spinning on empty reads forever.
            if terminal.input_closed() {
                break Ok(0);
            }
            // TUI-03: a lone ESC held by the parser resolves on this
            // tick once its timeout passes, even when the read itself
            // was empty — `flush_expired` is a no-op otherwise.
            let mut keys = parser.push(&bytes);
            if keys.is_empty() {
                keys = parser.flush_expired();
            }
            if !keys.is_empty() {
                // Ctrl-C is a normal key: the parser yields Key::CtrlC and
                // dispatch_key routes it per screen (quit in Browse, interrupt
                // in a session, close an overlay). Intercepting it here would
                // quit from inside a session or an overlay, which the key
                // handlers document against.
                // One read can carry a whole batch ("q" followed by more
                // keys typed or pasted behind it). Dispatch stops at quit
                // (DB-05): keys after the quitting one must not attach,
                // spawn, or mutate anything on the way out, and the parser
                // is reset so nothing it held can fire either. The loop's
                // own `app.quit` check then leaves.
                let quit = dispatch_batch(keys, |key| {
                    let replaced =
                        dispatch_key(&mut app, &root, tmux, &mut terminal, &mut jobs, key);
                    if replaced {
                        tick.held_pass = 0;
                    }
                    // A key means the user is here: never sit on a backed-off
                    // idle.
                    tick.idle_passes = 0;
                    tick.dirty = true;
                    app.quit
                });
                if quit {
                    parser = KeyParser::default();
                } else {
                    // End of this read batch: a trailing input burst goes
                    // out as one coalesced send instead of waiting for a
                    // following key to flush it.
                    jobs.flush_pending_input(&mut app, &root);
                }
            }
        }
    })();
    // Dropping the refresh handle ends its helper's `recv`, so the thread
    // exits before the terminal is restored. `ActionJobs` is dropped the
    // same way but deliberately NOT joined: its threads are detached, so
    // quitting during a slow spawn leaves at once instead of parking on
    // the launch sleeps DB-06 moved off the UI thread. The process exit
    // that follows ends the detached threads wherever they are, which is
    // why `q` asks twice while one of them is busy.
    drop(jobs);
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
    /// The frame the previous repaint replaced, kept so the next composition
    /// reuses its row allocations instead of building new strings.
    spare: Option<tui::Frame>,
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
    /// `NO_COLOR` is set to something: draw without the palette.
    no_color: bool,
}

impl LoopState {
    fn new(now: u64) -> Self {
        Self {
            size: (0, 0),
            painted: None,
            spare: None,
            last_screen: u8::MAX,
            dirty: true,
            refreshing: false,
            refresh_failed_logged: false,
            // The timer starts long expired so the first tick refreshes
            // without waiting out a full period.
            last_refresh: Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(Instant::now),
            now,
            idle_passes: 0,
            held_pass: 0,
            out: String::with_capacity(256),
            no_color: std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()),
        }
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
            Err(e) => Some(format!("restore failed: {e}")),
        }
    } else {
        None
    };
    let mut workers = registry::list(root)?;
    let warning = refresh_statuses(root, Some(&cfg), &mut workers, true);
    let orchestrator = worker::orchestrator_session_for_tui(tmux, root);
    let mut app = App {
        root: root.to_path_buf(),
        cfg,
        workers,
        selected: 0,
        screen: Screen::Browse,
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
        input: None,
        tree: tui::TreeIndex::default(),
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
        app.toast = Some((format!("return key not bound: {e}"), now_secs()));
    }
}

/// Dispatch one read's keys in order, stopping as soon as the action for a
/// key reports quit (DB-05). Remaining keys of the batch are dropped with
/// the batch vector, un-dispatched. Returns whether quit stopped the batch.
fn dispatch_batch<F>(keys: Vec<Key>, mut dispatch: F) -> bool
where
    F: FnMut(Key) -> bool,
{
    for key in keys {
        if dispatch(key) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_in_a_batch_stops_dispatch_of_the_rest() {
        // DB-05: batch [q, x] — `x` would attach/spawn if dispatched after
        // `q`; it must never reach the handler.
        let mut dispatched = Vec::new();
        let quit = dispatch_batch(
            vec![Key::Char('q'), Key::Char('x'), Key::Char('j')],
            |key| {
                let quit = key == Key::Char('q');
                dispatched.push(key);
                quit
            },
        );
        assert!(quit);
        assert_eq!(dispatched, vec![Key::Char('q')]);
    }

    #[test]
    fn batch_without_quit_dispatches_every_key() {
        let mut count = 0;
        let quit = dispatch_batch(vec![Key::Char('j'), Key::Char('k')], |_key| {
            count += 1;
            false
        });
        assert!(!quit);
        assert_eq!(count, 2);
    }
}
