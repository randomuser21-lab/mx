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
/// scrollback the dashboard offers rather than the size of one screen.
const PREVIEW_CAPTURE_LINES: usize = 600;

/// Status refresh shared by `list` and the dashboard. `cfg` is `None` when
/// the project has no Prime worker, so a broken config must not hide the
/// registry; refresh staples the sandbox status channels first, which needs
/// the real root rather than the config.
pub(crate) fn refresh_statuses(
    root: &Path,
    cfg: Option<&Config>,
    workers: &mut [Worker],
    complete: bool,
) -> Option<String> {
    worker::refresh_statuses(root, cfg, workers, complete)
}

pub(crate) fn run_tui(root: PathBuf, tmux: Tmux) -> Result<i32, String> {
    let cfg = Config::load(&root)?;
    if !tmux.available() {
        return Err("tmux is required but was not found in PATH".to_string());
    }
    // After a reboot the tmux server is empty but the state directory is not.
    let mut restore_note = None;
    if cfg.general.restore_on_start {
        match worker::restore(&root, &cfg, &tmux) {
            Ok(items) if !items.is_empty() => {
                let failed = items.iter().filter(|i| i.result.is_err()).count();
                restore_note = Some(if failed == 0 {
                    format!("restored {} worker(s)", items.len())
                } else {
                    format!(
                        "restored {} worker(s), {} failed",
                        items.len() - failed,
                        failed
                    )
                });
            }
            Ok(_) => {}
            Err(e) => restore_note = Some(format!("restore failed: {}", e)),
        }
    }
    let mut workers = registry::list(&root)?;
    let warning = refresh_statuses(&root, Some(&cfg), &mut workers, true);
    let mut app = App {
        root: root.clone(),
        cfg,
        workers,
        selected: 0,
        screen: Screen::Browse,
        preview: String::new(),
        preview_scroll: 0,
        preview_for: String::new(),
        preview_activity: None,
        toast: None,
        orchestrator: worker::orchestrator_session_for_tui(&tmux, &root),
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
    if let Some(note) = restore_note {
        app.toast = Some((note, now_secs()));
    }
    if let Some(warning) = warning {
        app.toast = Some((warning, now_secs()));
    }
    let mut terminal = Terminal::new()?;
    let mut parser = KeyParser::default();
    let return_key = app.cfg.general.return_key.trim().to_string();
    if !return_key.is_empty() && tmux::inside_tmux() {
        if let Err(e) = tmux.bind_return_key(&return_key, &app.orchestrator) {
            app.toast = Some((format!("return key not bound: {}", e), now_secs()));
        }
    }
    // The registry scan and the tmux sweep take tens of milliseconds and used
    // to run inline, stalling input and painting while they did. A helper
    // thread owns them now: the dashboard asks for a refresh and keeps drawing
    // whatever it already has until the answer arrives.
    //
    // One arena, taken before that thread exists: the parse scratch is the only
    // reason a second arena would ever hold pages, and limiting it here keeps
    // the resident set at the single-threaded figure.
    crate::util::limit_malloc_arenas();
    let (request_tx, request_rx) = std::sync::mpsc::channel::<()>();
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
    let (result_tx, result_rx) = std::sync::mpsc::channel::<Result<tui::Refresh, String>>();
    let refresh_thread = {
        let root = root.clone();
        let cfg = app.cfg.clone();
        std::thread::spawn(move || {
            let mut previous: Option<registry::Listing> = None;
            // Line counts memo, kept here so a pass stats each channel and
            // reads only the bytes appended since the previous one.
            let mut counter = crate::feed::Counter::new();
            while request_rx.recv().is_ok() {
                // Keep only the newest handed-back list; anything older is
                // already superseded.
                while let Ok(list) = recycle_rx.try_recv() {
                    previous = Some(list);
                }
                // The parse scratch for a large registry would otherwise stay
                // resident in this thread's malloc arena between passes.
                let outcome = registry::list_snapshot(&root, previous.take()).map(|mut listing| {
                    let warning =
                        refresh_statuses(&root, Some(&cfg), &mut listing.workers, true);
                    let feed = counter.scan(&root, &listing.workers);
                    tui::Refresh {
                        pass: listing.pass,
                        workers: listing.workers,
                        warning,
                        feed,
                    }
                });
                crate::util::release_free_memory();
                if result_tx.send(outcome).is_err() {
                    break;
                }
                // Coalesce whatever piled up while this pass ran.
                while request_rx.try_recv().is_ok() {}
            }
        })
    };
    let mut refreshing = false;
    let mut last_refresh = Instant::now() - Duration::from_secs(10);
    let mut last_preview = Instant::now() - Duration::from_secs(10);
    let mut preview_tick: u64 = 0;
    // Generation of the list currently in `app.workers`. A list replaced by an
    // action (restart, kill, delete) was read at an unknown generation, so it is
    // held at 0: the next pass then parses instead of recycling a possible stale
    // record.
    let mut held_pass: u32 = 0;

    let mut last_size = (0usize, 0usize);
    let mut last_screen = u8::MAX;
    let mut painted: Option<tui::Frame> = None;
    let mut dirty = true;
    let result = (|| -> Result<i32, String> {
        loop {
            if app.quit {
                break Ok(0);
            }
            // The window size is an ioctl, not a fork: safe to poll every tick.
            let size = terminal.size();
            if size != last_size {
                last_size = size;
                app.size = size;
                // A frame composed for the old geometry says nothing about the
                // cells the terminal still shows after the resize: diffing
                // against it would skip the rows that need rewriting, and the
                // rows outside the new frame would never be touched at all.
                // Clear and forget the cache, so the next paint covers the
                // whole screen.
                terminal
                    .clear_screen()
                    .map_err(|e| format!("cannot clear: {}", e))?;
                painted = None;
                dirty = true;
            }
            // Expire the toast first: it must not keep triggering the
            // refresh path, or the dashboard never goes quiet again.
            if let Some((_, until)) = app.toast.as_ref() {
                if now_secs() > *until + 4 {
                    app.toast = None;
                    dirty = true;
                }
            }
            // Collect an answer first: it is the newest worker list there is,
            // and applying it may itself need a repaint.
            let mut applied = false;
            while let Ok(outcome) = result_rx.try_recv() {
                refreshing = false;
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
                            let _ = recycle_tx
                                .try_send(registry::Listing { pass: held_pass, workers: old });
                        }
                        held_pass = refresh.pass;
                        // Counts arrive with the list they describe: a badge
                        // is a subtraction between these two maps, done at
                        // paint time, so nothing here touches the filesystem.
                        tui::absorb_feed(&mut app, &refresh.feed);
                    }
                    Err(e) => {
                        log::error("dashboard refresh", &e);
                        app.toast = Some((e, now_secs()));
                    }
                }
                applied = true;
                dirty = true;
            }
            // The list handed over by the refresh thread drops its predecessor
            // here, so this is where the old records' pages land. Release them
            // rather than letting the resident set track the largest list the
            // dashboard ever held.
            if applied {
                crate::util::release_free_memory();
            }
            let refresh_due = last_refresh.elapsed() >= Duration::from_secs(2);
            let preview_due = last_preview.elapsed() >= Duration::from_millis(1500);
            if refresh_due && !refreshing {
                if request_tx.send(()).is_ok() {
                    refreshing = true;
                }
                last_refresh = Instant::now();
            }
            if dirty || refresh_due || preview_due {
                if app.selected >= app.workers.len() && !app.workers.is_empty() {
                    app.selected = app.workers.len() - 1;
                }
                // A refresh can drop the selected record or move it out of
                // the active filter's shown set; keep the selection on a
                // visible worker so the preview tracks the list.
                tui::snap_selection(&mut app);
                let target = app.workers.get(app.selected).cloned();
                if let Some(selected_worker) = target {
                    let session = selected_worker.session.clone();
                    let preview_tmux = worker::tmux_for(&selected_worker);
                    let retarget = app.preview_for.as_str() != &*session;
                    if last_preview.elapsed() >= Duration::from_millis(1500) || retarget {
                        // `window_activity` is tmux's own output clock: it
                        // moves when the pane writes and stands still when it
                        // does not, and it reads as absent when the session is
                        // gone. One call therefore answers both "is it alive"
                        // and "would a capture say anything new", which is two
                        // calls fewer than probing and capturing blindly on an
                        // idle worker. Its resolution is one second, so a pane
                        // that wrote twice inside the same second could still
                        // differ from the last capture: re-read on a slow
                        // cadence so the preview can never stay stale.
                        preview_tick += 1;
                        // `is_multiple_of` is stable only past this
                        // toolchain (1.85); keep the modulo and the allow.
                        #[allow(clippy::manual_is_multiple_of)]
                        let resync = preview_tick % 4 == 0;
                        match preview_tmux.activity(&session) {
                            None => {
                                app.preview = format!("session {} is not running", session);
                                app.preview_activity = None;
                            }
                            Some(activity) => {
                                let fresh = retarget || resync || app.preview_activity != Some(activity);
                                if fresh {
                                    // Follow mode: a parked view stays on the
                                    // text the reader put it on, so a capture
                                    // arriving under it must not make that text
                                    // jump. Only a view already at the tail
                                    // rides the new output. `after_capture` owns
                                    // that rule so a test can drive it.
                                    let before = tui::preview_len(&app);
                                    match preview_tmux.capture(&session, PREVIEW_CAPTURE_LINES) {
                                        Ok(raw) => {
                                            app.preview = sanitize_terminal_text(&raw);
                                        }
                                        Err(e) => {
                                            app.preview = format!("cannot read session: {}", e);
                                        }
                                    }
                                    if retarget {
                                        app.preview_scroll = 0;
                                    } else {
                                        tui::after_capture(&mut app, before);
                                    }
                                }
                                app.preview_activity = Some(activity);
                            }
                        }
                        app.preview_for = session.to_string();
                        // The preview is showing this worker, so what it has
                        // written is no longer news: clear its badge the way
                        // opening an inbox does.
                        tui::mark_viewed(&mut app, &selected_worker.name);
                        last_preview = Instant::now();
                    }
                } else {
                    app.preview.clear();
                    tui::invalidate_preview(&mut app);
                    // With nothing selected there is no capture to wait for;
                    // leaving the timer stale would keep the loop awake.
                    last_preview = Instant::now();
                }
                dirty = true;
            }
            if dirty {
                let screen = tui::screen_id(&app);
                if screen != last_screen {
                    // An overlay changes what the whole screen means: forget
                    // the cached rows and clear, rather than diffing the old
                    // picture against the new one.
                    last_screen = screen;
                    terminal
                        .clear_screen()
                        .map_err(|e| format!("cannot clear: {}", e))?;
                    painted = None;
                }
                let frame = tui::compose(&app, size.0, size.1);
                let mut out = String::with_capacity(size.0 * 4 + 256);
                tui::paint(&frame, painted.as_ref(), &mut out);
                if !out.is_empty() {
                    terminal
                        .draw(&out)
                        .map_err(|e| format!("cannot draw: {}", e))?;
                }
                painted = Some(frame);
                dirty = false;
            }
            // Block until the terminal has input or the next refresh is due,
            // instead of spinning a fixed poll window. The timeout only caps
            // how long a window resize can go unnoticed; a longer one here
            // would trade CPU for a laggy resize, which is not a trade worth
            // making — `poll` costs nothing while it waits.
            let refresh_in = Duration::from_secs(2)
                .saturating_sub(last_refresh.elapsed())
                .min(Duration::from_millis(1500).saturating_sub(last_preview.elapsed()));
            let mut wait = refresh_in.min(Duration::from_millis(250));
            if refreshing {
                // A result may already be waiting on the channel.
                wait = wait.min(Duration::from_millis(25));
            }
            if let Some((_, until)) = app.toast.as_ref() {
                let toast_in = Duration::from_secs(until + 4)
                    .saturating_sub(Duration::from_secs(now_secs()));
                wait = wait.min(toast_in);
            }
            if !wait.is_zero() {
                terminal.wait_readable(wait);
            }
            let bytes = terminal.read_input();
            if !bytes.is_empty() {
                if bytes == b"\x03" {
                    app.quit = true;
                    continue;
                }
                for key in parser.push(&bytes) {
                    if let Some(action) = tui::handle_key(&mut app, key) {
                        // Restart, kill, delete, status and spawn each assign
                        // a freshly read `app.workers`: that list's generation
                        // is unknown here, so it must not be recycled as if it
                        // came from a tagged pass.
                        let replaced = matches!(
                            &action,
                            Action::Spawn { .. }
                                | Action::Restart(_)
                                | Action::Kill(_)
                                | Action::Delete(_)
                                | Action::Status(..)
                        );
                        match handle_action(&mut app, &root, &tmux, &mut terminal, action)? {
                            ActionFlow::Continue => {}
                            ActionFlow::Quit => {
                                app.quit = true;
                                break;
                            }
                        }
                        if replaced {
                            held_pass = 0;
                        }
                    }
                    dirty = true;
                }
            }
        }
    })();
    // Dropping the sender ends the helper's `recv`, so the thread exits before
    // the terminal is restored.
    drop(request_tx);
    drop(recycle_tx);
    let _ = refresh_thread.join();
    terminal.leave_raw();
    result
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
            match worker::restart(root, &app.cfg, tmux, &name, false) {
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
            if let Some(warning) = refresh_statuses(root, Some(&app.cfg), &mut list, true) {
                app.toast = Some((warning, now_secs()));
            }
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
            if let Some(warning) = refresh_statuses(root, Some(&app.cfg), &mut list, true) {
                app.toast = Some((warning, now_secs()));
            }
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
                Some(path) if path.exists() => match crate::log::read_tail(&path, crate::tui::LOG_LINES)
                {
                    Ok(lines) => lines
                        .iter()
                        .map(|line| sanitize_terminal_text(line))
                        .collect(),
                    Err(e) => vec![format!("cannot read {}: {}", path.display(), e)],
                },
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
