//! Key handling: the top-level router and one handler per screen. Produces an
//! `Action` for the loop; never touches the disk or tmux.

use super::{
    close_log, help_window, jump_selection, max_help_scroll, move_selection, scroll_log,
    scroll_log_end, scroll_log_start, selected_worker, snap_selection, Action, App, NewAgentForm,
    Screen, Typing,
};
use crate::term::Key;
use crate::worker::descendants_from;

/// Smallest terminal that can show every row of the new-worker form, as
/// `draw_new_form` draws it. Key handling and the painter must agree on this:
/// routing keys to a form the painter replaced with a "terminal too small"
/// notice would let Ctrl-S or Enter spawn from a prompt nobody can see.
pub(crate) const FORM_MIN_SIZE: (usize, usize) = (50, 21);

/// Longest paste a text field accepts, in characters (TUI-03). Fields
/// are single-line prompts rendered clipped to the pane; the parser's
/// 1 MiB paste bound is for forwarding whole pastes to a worker pane,
/// not for a filter string. Truncating here also keeps `Field::insert`
/// (one byte-index walk per character) bounded.
const PASTE_FIELD_MAX_CHARS: usize = 4096;

/// Sanitize a paste for insertion into a text field: control
/// characters are dropped, a tab becomes one space, carriage
/// returns are dropped
/// (a CRLF paste reads as one line break, not two invisible moves),
/// and a newline either survives (`allow_newline`, the multi-line
/// task field) or becomes a space so single-line fields stay one
/// line. The field's own rendering sanitizes again on the way out.
fn paste_for_field(text: &str, allow_newline: bool) -> String {
    text.chars()
        .filter_map(|ch| {
            if ch == '\n' {
                Some(if allow_newline { '\n' } else { ' ' })
            } else if ch == '\t' {
                Some(' ')
            } else if ch.is_control() {
                None
            } else {
                Some(ch)
            }
        })
        .take(PASTE_FIELD_MAX_CHARS)
        .collect()
}

pub(crate) fn handle_key(app: &mut App, key: Key) -> Option<Action> {
    let visible = app.size.0 >= 48 && app.size.1 >= 12;
    // The form is only drawn at or above `FORM_MIN_SIZE`; below it the painter
    // shows a notice instead, so no key may reach the form.
    let form_visible = app.size.0 >= FORM_MIN_SIZE.0 && app.size.1 >= FORM_MIN_SIZE.1;
    if !visible {
        return handle_key_tiny(app, &key);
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
    if app.input.is_some() {
        return handle_typing_key(app, key);
    }
    match app.screen {
        Screen::Browse => handle_browse_key(app, &key),
        Screen::ConfirmKill(ref name) => {
            let name = name.clone();
            // Closing a whole team takes a deliberate `y`, not a stray Enter.
            let alone = descendants_from(&app.workers, &name).is_empty();
            handle_confirm_key(app, &name, &key, Action::Kill, alone)
        }
        Screen::ConfirmRestart(ref name) => {
            let name = name.clone();
            handle_confirm_key(app, &name, &key, Action::Restart, true)
        }
        Screen::ConfirmDelete(ref name) => {
            let name = name.clone();
            handle_confirm_key(app, &name, &key, Action::Delete, false)
        }
        Screen::New(_) => handle_new_form_key(app, key, form_visible),
        Screen::Log => handle_log_key(app, &key),
        Screen::Help { .. } => handle_help_key(app, &key),
    }
}

/// Typing mode: keystrokes go to the worker's session. Esc is the only key the
/// dashboard keeps, so there is always a way out; `CtrlC` goes to the session,
/// where it usually interrupts the running job.
///
/// A paste is forwarded whole as text (TUI-03), so its newlines and
/// command-looking bytes reach the session as one paste.
fn handle_typing_key(app: &mut App, key: Key) -> Option<Action> {
    if key == Key::Esc {
        app.input = None;
        return None;
    }
    if app.typing_target().is_none() {
        // Latched: a worker that comes back must not receive the rest of a
        // sentence whose start was dropped.
        if let Some(typing) = app.input.as_mut() {
            typing.stopped = true;
        }
        return None;
    }
    Some(match key {
        Key::Paste(text) => Action::InputPaste(text),
        other => Action::Input(other),
    })
}

/// Keys while the dashboard is too small to draw: only the escape hatch is
/// live. Whatever was taking text must still be escapable on a tiny screen; q
/// quits otherwise, so a wedged dashboard can always be left.
fn handle_key_tiny(app: &mut App, key: &Key) -> Option<Action> {
    // A paste on a tiny screen inserts nowhere (the prompt it would
    // edit is not drawn) and must not quit via a pasted `q` (TUI-03).
    if matches!(key, Key::Paste(_)) {
        return None;
    }
    // The window can shrink in the middle of a word: a `q` that was text a
    // moment ago is not a command now.
    let takes_text = app.input.is_some() || app.filtering || matches!(app.screen, Screen::New(_));
    if takes_text && *key == Key::Char('q') {
        return None;
    }
    if app.input.is_some() {
        if *key == Key::Esc {
            app.input = None;
        }
    } else if app.filtering && matches!(key, Key::Esc | Key::CtrlC) {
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
        // Pasting into the filter inserts as literal text (TUI-03):
        // the old parser dropped the whole paste, so a pasted search
        // term did nothing; a pasted `/` or `x` must never be re-read
        // as a command either.
        Key::Paste(text) => app.filter.insert_str(&paste_for_field(&text, false)),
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

fn selected_name(app: &App) -> Option<String> {
    selected_worker(app).map(|worker| worker.name.to_string())
}

/// Keys on the main Browse screen: navigation, view scrolling, worker actions
/// and the transitions into the overlays.
fn handle_browse_key(app: &mut App, key: &Key) -> Option<Action> {
    match key {
        Key::Char('q') | Key::CtrlC => Some(Action::Quit),
        Key::Char('i') => {
            app.input = selected_worker(app).map(Typing::on);
            None
        }
        // An applied filter stays until Esc, as its no-match hint says.
        Key::Esc => {
            app.filter.clear_line();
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
            app.screen = Screen::New(NewAgentForm::for_app(app));
            None
        }
        Key::Enter | Key::Char('o') => {
            selected_worker(app).map(|a| Action::Open(a.session.to_string()))
        }
        Key::Char('r') => selected_name(app).map(|name| {
            app.screen = Screen::ConfirmRestart(name);
            Action::None
        }),
        Key::Char('d') => {
            selected_worker(app).map(|a| Action::Status(a.name.to_string(), "done".to_string()))
        }
        Key::Char('P') => {
            selected_worker(app).map(|a| Action::Status(a.name.to_string(), "paused".to_string()))
        }
        Key::Char('x') => selected_name(app).map(|name| {
            app.screen = Screen::ConfirmKill(name);
            Action::None
        }),
        Key::Delete | Key::Char('X') => selected_name(app).map(|name| {
            app.screen = Screen::ConfirmDelete(name);
            Action::None
        }),
        // Help always opens on its first table row: a stale position would
        // hide the top of the list from a reader who never scrolled.
        Key::Char('?') => {
            app.screen = Screen::Help { scroll: 0 };
            None
        }
        // The overlay's text is read by the caller: key handling never
        // touches the disk. `Action::OpenLog` comes back already filled.
        Key::Char('L') => Some(Action::OpenLog),
        // Paste falls through to this wildcard with every other unbound
        // key: on the browse screen a paste is dropped whole (TUI-03) —
        // its bytes are data for a field or a session, never commands, so
        // a pasted `x`, `r` or `q` must not kill, restart or quit.
        _ => None,
    }
}

/// Confirm overlay (kill / restart / delete): y confirms, the dismiss keys back
/// out. `action` builds the resulting variant; `enter_confirms` is false for
/// delete and for closing a worker with descendants, where Enter is a no-op.
fn handle_confirm_key(
    app: &mut App,
    name: &str,
    key: &Key,
    action: fn(String) -> Action,
    enter_confirms: bool,
) -> Option<Action> {
    // A paste never confirms (TUI-03): it reaches neither branch below
    // (`Key::Paste` is neither `y` nor a dismiss key), so a pasted `y`
    // cannot confirm a kill/restart/delete.
    let confirms = matches!(key, Key::Char('y' | 'Y')) || (enter_confirms && *key == Key::Enter);
    if confirms {
        let n = name.to_string();
        app.screen = Screen::Browse;
        Some(action(n))
    } else if matches!(key, Key::Esc | Key::Char('n' | 'N') | Key::CtrlC) {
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
    form.sent = false;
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
            form.focus = (form.focus + 1) % 4;
            (None, true)
        }
        Key::BackTab => {
            form.focus = (form.focus + 3) % 4;
            (None, true)
        }
        // Enter in the task field inserts a newline: tasks are often
        // multi-line. Ctrl-S creates the worker from any field.
        Key::Enter if form.focus == 3 => {
            form.task.insert('\n');
            (None, true)
        }
        Key::CtrlS | Key::Enter => (spawn_from_form(app, form), true),
        key @ (Key::Left | Key::Right | Key::Char('h' | 'l')) if form.focus == 1 => {
            let n = form.harnesses.len();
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
                _ => return (None, true),
            };
            form.error = None;
            let allow_newline = form.focus == 3;
            match key {
                Key::Char(ch) => field.insert(ch),
                // Pasting into the focused field inserts as literal
                // text (TUI-03); the harness selector (focus 1) never
                // reaches this arm — the field match above returns
                // early for it — so a paste there is simply dropped.
                Key::Paste(text) => field.insert_str(&paste_for_field(&text, allow_newline)),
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
    let Some(harness) = form.harnesses.get(form.harness_idx).cloned() else {
        form.error = Some("No harness is configured.".to_string());
        return None;
    };
    let task = form.task.text.trim().to_string();
    let model = form.model.text.trim().to_string();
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
        form.error = Some(format!("A worker named `{name}` already exists."));
        form.focus = 0;
        return None;
    }
    form.sent = true;
    Some(Action::Spawn {
        form: form.id,
        name,
        harness,
        task,
        model,
    })
}

/// Keys on the log overlay: scrolling plus the dismiss keys.
fn handle_log_key(app: &mut App, key: &Key) -> Option<Action> {
    match key {
        // The same dismiss keys as the help box: none of them may quit.
        Key::Char('L' | 'q') | Key::Esc | Key::CtrlC => {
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

/// Keys on the help overlay: any dismiss key closes it, none may quit, and the
/// scroll keys walk a table taller than the box.
fn handle_help_key(app: &mut App, key: &Key) -> Option<Action> {
    match key {
        // Closing drops the position with the variant, so reopening starts at
        // the top: nothing about the dismissed overlay survives to be reused.
        Key::Char('?' | 'q') | Key::Esc | Key::CtrlC => {
            app.screen = Screen::Browse;
            None
        }
        Key::PageUp => {
            scroll_help(app, -1);
            None
        }
        Key::PageDown => {
            scroll_help(app, 1);
            None
        }
        Key::Home => {
            set_help_scroll(app, 0);
            None
        }
        Key::End => {
            set_help_scroll(app, max_help_scroll(app));
            None
        }
        _ => None,
    }
}

/// Move the help table by whole pages. One page is exactly the rows the box
/// shows, so a press moves what the reader can see and the position always
/// lands on a screen boundary; the result is clamped, never past the ends.
fn scroll_help(app: &mut App, pages: isize) {
    let window = help_window(app.size.1).max(1);
    let max = max_help_scroll(app);
    let step = window.saturating_mul(pages.unsigned_abs());
    let Screen::Help { scroll } = &mut app.screen else {
        return;
    };
    let current = (*scroll).min(max);
    *scroll = if pages >= 0 {
        current.saturating_add(step).min(max)
    } else {
        current.saturating_sub(step)
    };
}

/// Park the help table on a row, clamped to the last screen. `End` uses this,
/// so the last row of the table is always reachable on a box that clips it.
fn set_help_scroll(app: &mut App, to: usize) {
    let max = max_help_scroll(app);
    if let Screen::Help { scroll } = &mut app.screen {
        *scroll = to.min(max);
    }
}
