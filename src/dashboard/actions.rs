//! The key-to-action bridge: turn one buffered read into a lifecycle call and
//! report whether it replaced `app.workers` (whose generation then becomes
//! unknown to the recycler).

use super::refresh_statuses;
use crate::log;
use crate::registry;
use crate::term::{Key, Terminal};
use crate::tmux::{self, Tmux};
use crate::tui::{self, Action, App, Screen};
use crate::util::{now_secs, sanitize_terminal_text};
use crate::worker::{self, SpawnRequest};
use std::path::Path;

/// Turn one buffered read into actions. Returns whether the action replaced
/// `app.workers`, which means the list's generation is unknown.
pub(super) fn dispatch_key(
    app: &mut App,
    root: &Path,
    tmux: &Tmux,
    terminal: &mut Terminal,
    key: Key,
) -> bool {
    let Some(action) = tui::handle_key(app, key) else {
        return false;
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
    match handle_action(app, root, tmux, terminal, action) {
        ActionFlow::Continue => {}
        ActionFlow::Quit => app.quit = true,
    }
    replaced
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
) -> ActionFlow {
    match action {
        Action::None => ActionFlow::Continue,
        Action::Quit => ActionFlow::Quit,
        Action::Open(session) => {
            // Resolve the worker's own socket: a session created before the
            // move to per-project servers lives on the shared one.
            let worker = app
                .workers
                .iter()
                .find(|w| w.session.as_ref() == session.as_str())
                .cloned();
            let target = worker
                .as_ref().map_or_else(|| tmux.clone(), crate::worker::tmux_for);
            // The preview is gone: attaching is now the moment a worker counts
            // as read, so its unread badge clears here (keyed by record name,
            // which is what the feed and `seen` use).
            if let Some(worker) = worker.as_ref() {
                tui::mark_viewed(app, &worker.name);
            }
            if !target.session_live(&session) {
                app.toast = Some((
                    format!("{session} is not running - press r to restart it"),
                    now_secs(),
                ));
                return ActionFlow::Continue;
            }
            if tmux::inside_tmux() {
                match target.switch_client(&session) {
                    Ok(()) => return ActionFlow::Quit,
                    Err(e) => {
                        log::error("dashboard switch_client", &e);
                        app.toast = Some((format!("switch: {e}"), now_secs()));
                        return ActionFlow::Continue;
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
                app.toast = Some((format!("attach: {e}"), now_secs()));
            }
            ActionFlow::Continue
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
                &SpawnRequest {
                    name: name.clone(),
                    harness,
                    task,
                    dir: None,
                    resume: false,
                    fresh: false,
                    created: None,
                    orchestrator: None,
                    parent: None,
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
                        format!("{name} started")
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
            ActionFlow::Continue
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
            ActionFlow::Continue
        }
        Action::Kill(name) => {
            match worker::kill(root, tmux, &name, false, false) {
                Ok(()) => app.toast = Some((format!("{name} killed"), now_secs())),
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
                    return ActionFlow::Continue;
                }
            };
            let (warning, activity) = refresh_statuses(root, Some(&app.cfg), &mut list, true);
            if let Some(warning) = warning {
                app.toast = Some((warning, now_secs()));
            }
            app.pane_activity = activity;
            app.workers = list;
            ActionFlow::Continue
        }
        Action::Delete(name) => {
            match worker::kill(root, tmux, &name, true, false) {
                Ok(()) => app.toast = Some((format!("{name} deleted"), now_secs())),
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
                    return ActionFlow::Continue;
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
            ActionFlow::Continue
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
            ActionFlow::Continue
        }
        Action::InputPaste(text) => {
            // TUI-03 (minimal hook, see submit-result): one paste goes
            // to the pane as text via `type_text` — multiline pastes
            // travel as a single bracketed block, nothing is submitted.
            let Some(worker) = app.workers.get(app.selected).cloned() else {
                app.input = false;
                return ActionFlow::Continue;
            };
            let target = crate::worker::tmux_for(&worker);
            match target.type_text(&worker.session, &text) {
                Ok(()) => {}
                Err(e) => {
                    log::error("dashboard input paste", &e);
                    app.toast = Some((format!("paste: {e}"), now_secs()));
                    app.input = false;
                }
            }
            ActionFlow::Continue
        }
        Action::Input(key) => {
            let Some(worker) = app.workers.get(app.selected).cloned() else {
                app.input = false;
                return ActionFlow::Continue;
            };
            let target = crate::worker::tmux_for(&worker);
            match target.send_key(&worker.session, key) {
                Ok(()) => {}
                Err(e) => {
                    log::error("dashboard input", &e);
                    app.toast = Some((format!("input: {e}"), now_secs()));
                    app.input = false;
                }
            }
            ActionFlow::Continue
        }
        Action::Status(name, status) => {
            match worker::set_status(root, &name, &status) {
                Ok(_) => app.toast = Some((format!("{name} {status}"), now_secs())),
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
            ActionFlow::Continue
        }
    }
}
