//! Key handling: the top-level router and one handler per screen. Produces an
//! `Action` for the loop; never touches the disk or tmux.

use super::*;
use crate::term::Key;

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
    // The registry can change under an applied filter (a refresh, a kill, a
    // spawn). `selected` indexes `workers`, not the shown set, so it can end
    // up naming a row the filter hides. Snap back onto a visible worker
    // before any key becomes an Open/Kill/Restart/Status action on it.
    snap_selection(app);
    // Typing mode: keystrokes go to the worker's session. Esc is the only key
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
            handle_confirm_key(app, &name, key, Action::Kill, true)
        }
        Screen::ConfirmRestart(ref name) => {
            let name = name.clone();
            handle_confirm_key(app, &name, key, Action::Restart, true)
        }
        Screen::ConfirmDelete(ref name) => {
            let name = name.clone();
            handle_confirm_key(app, &name, key, Action::Delete, false)
        }
        Screen::New(_) => handle_new_form_key(app, key, form_visible),
        Screen::Log => handle_log_key(app, key),
        Screen::Help => handle_help_key(app, key),
        Screen::Panels => handle_panels_key(app, key),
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
        if matches!(app.screen, Screen::Log) {
            close_log(app);
        } else {
            app.screen = Screen::Browse;
        }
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
        Key::Char('p') => {
            app.screen = Screen::Panels;
            None
        }
        Key::Char('P') => app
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

/// Confirm overlay (kill / restart / delete): y confirms, the dismiss keys back
/// out. `action` builds the resulting variant; `enter_confirms` is false for
/// delete, where Enter is a no-op.
fn handle_confirm_key(
    app: &mut App,
    name: &str,
    key: Key,
    action: fn(String) -> Action,
    enter_confirms: bool,
) -> Option<Action> {
    let confirms =
        matches!(key, Key::Char('y') | Key::Char('Y')) || (enter_confirms && key == Key::Enter);
    if confirms {
        let n = name.to_string();
        app.screen = Screen::Browse;
        Some(action(n))
    } else if matches!(key, Key::Esc | Key::Char('n') | Key::Char('N') | Key::CtrlC) {
        app.screen = Screen::Browse;
        None
    } else {
        None
    }
}

/// Keys on the new-agent form: field focus, harness cycling, and the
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
            form.focus = (form.focus + 1) % 5;
            (None, true)
        }
        Key::BackTab => {
            form.focus = (form.focus + 4) % 5;
            (None, true)
        }
        // Enter in the task field inserts a newline: tasks are often
        // multi-line. Ctrl-S creates the worker from any field.
        Key::Enter if form.focus == 3 => {
            form.task.insert('\n');
            (None, true)
        }
        Key::CtrlS | Key::Enter => (spawn_from_form(app, form), true),
        key @ (Key::Left | Key::Right | Key::Char('h') | Key::Char('l')) if form.focus == 1 => {
            let n = app.cfg.enabled_harnesses().count();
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
                3 => &mut form.task,
                4 => &mut form.mx_tools,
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
    let pickable = app.cfg.enabled_harnesses().collect::<Vec<_>>();
    let Some(harness) = pickable.get(form.harness_idx) else {
        form.error = Some("No harness is configured.".to_string());
        return None;
    };
    let harness = harness.name.clone();
    let task = form.task.text.trim().to_string();
    let model = form.model.text.trim().to_string();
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
        mx_tools,
        model,
    })
}

/// Keys on the log overlay: scrolling plus the dismiss keys.
fn handle_log_key(app: &mut App, key: Key) -> Option<Action> {
    match key {
        // The same dismiss keys as the help box: none of them may quit.
        Key::Char('L') | Key::Char('q') | Key::Esc | Key::CtrlC => {
            close_log(app);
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

/// Keys on the panels overlay: any dismiss key closes it, none may quit.
fn handle_panels_key(app: &mut App, key: Key) -> Option<Action> {
    if matches!(key, Key::Esc | Key::Char('p') | Key::Char('q') | Key::CtrlC) {
        app.screen = Screen::Browse;
    }
    None
}