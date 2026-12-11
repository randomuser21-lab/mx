//! Key handling: typing mode, confirms, the new-agent form, help, tiny screens.

use super::*;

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
fn overlays_have_their_own_screen_id() {
    let app = app_with(Screen::New(NewAgentForm::new(&Config::default())));
    assert_eq!(screen_id(&app), 1);
    assert_eq!(screen_id(&app_with(Screen::Browse)), 0);
}

#[test]
fn delete_shortcut_asks_for_confirmation() {
    let agent = crate::registry::Worker {
        incarnation: "".into(),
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
        incarnation: "".into(),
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
fn a_tiny_screen_dismissal_clears_the_log_overlay_state() {
    let mut app = app_with(Screen::Log);
    app.size = (40, 10);
    app.log = vec!["line one".into(), "line two".into()];
    app.log_scroll = 1;
    assert!(handle_key(&mut app, Key::Esc).is_none());
    assert!(matches!(app.screen, Screen::Browse));
    assert!(app.log.is_empty(), "the dismissed log kept its text");
    assert_eq!(app.log_scroll, 0, "the dismissed log kept its scroll");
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
fn paste_on_the_browse_screen_is_dropped_whole() {
    // TUI-03: pasted command bytes are data, never commands.
    let mut app = app_with(Screen::Browse);
    one_worker(&mut app);
    assert_eq!(
        handle_key(&mut app, Key::Paste("x r q d \n y".to_string())),
        None
    );
    assert!(matches!(app.screen, Screen::Browse));
    assert!(!app.quit && !app.input);
}

#[test]
fn paste_into_the_filter_inserts_literal_text() {
    let mut app = app_with(Screen::Browse);
    app.filtering = true;
    assert_eq!(
        handle_key(&mut app, Key::Paste("alp\nha\t/x\u{7}".to_string())),
        None
    );
    // Newline/tabs flatten to single spaces, other controls drop, and
    // the pasted `/` is text — it must not re-open anything.
    assert_eq!(app.filter.text, "alp ha /x");
    assert!(app.filtering, "a paste must not apply or cancel the filter");
}

#[test]
fn paste_in_typing_mode_is_forwarded_whole() {
    let mut app = app_with(Screen::Browse);
    one_worker(&mut app);
    assert_eq!(handle_key(&mut app, Key::Char('i')), None);
    assert!(app.input);
    assert_eq!(
        handle_key(&mut app, Key::Paste("do x\nthen q".to_string())),
        Some(Action::InputPaste("do x\nthen q".to_string()))
    );
    assert!(app.input, "a paste must not leave typing mode");
    assert_eq!(handle_key(&mut app, Key::Esc), None);
    assert!(!app.input);
}

#[test]
fn a_pasted_y_does_not_confirm_a_kill() {
    let mut app = app_with(Screen::ConfirmKill("old".to_string()));
    assert!(handle_key(&mut app, Key::Paste("y".to_string())).is_none());
    assert!(matches!(app.screen, Screen::ConfirmKill(ref n) if n == "old"));
    let mut app = app_with(Screen::ConfirmDelete("old".to_string()));
    assert!(handle_key(&mut app, Key::Paste("y\ny".to_string())).is_none());
    assert!(matches!(app.screen, Screen::ConfirmDelete(_)));
}

#[test]
fn paste_into_the_new_worker_form_fields() {
    let mut app = app_with(Screen::New(NewAgentForm::new(&Config::default())));
    // Name (focus 0, single-line): a pasted newline flattens.
    assert!(handle_key(&mut app, Key::Paste("agent-1\n-x".to_string())).is_none());
    // Task (focus 3, multi-line): CRLF is one line break.
    if let Screen::New(form) = &mut app.screen {
        form.focus = 3;
    }
    assert!(handle_key(&mut app, Key::Paste("line1\r\nline2".to_string())).is_none());
    // Harness selector (focus 1): a paste is dropped, not cycled.
    if let Screen::New(form) = &mut app.screen {
        form.focus = 1;
    }
    assert!(handle_key(&mut app, Key::Paste("claude".to_string())).is_none());
    if let Screen::New(form) = &app.screen {
        assert_eq!(form.name.text, "agent-1 -x");
        assert_eq!(form.task.text, "line1\nline2");
        assert_eq!(form.harness_idx, NewAgentForm::new(&Config::default()).harness_idx);
    } else {
        panic!("form must stay open");
    }
}

#[test]
fn paste_on_a_tiny_screen_is_ignored() {
    let mut app = app_with(Screen::Browse);
    app.size = (40, 10);
    app.filtering = true;
    assert!(handle_key(&mut app, Key::Paste("q\nalp".to_string())).is_none());
    assert!(app.filtering && app.filter.text.is_empty() && !app.quit);
}
