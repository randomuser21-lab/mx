//! Key handling: typing mode, confirms, the new-agent form, help, tiny screens.

use super::*;

#[test]
fn typing_mode_forwards_every_key_but_escape() {
    let mut app = app_with(Screen::Browse);
    one_worker(&mut app);
    // `i` is a dashboard key until a worker is selected.
    assert_eq!(handle_key(&mut app, Key::Char('i')), None);
    assert!(app.input.is_some());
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
    assert!(app.input.is_none());
    assert_eq!(handle_key(&mut app, Key::Char('q')), Some(Action::Quit));
}

#[test]
fn no_worker_means_no_typing_mode() {
    let mut app = app_with(Screen::Browse);
    assert_eq!(handle_key(&mut app, Key::Char('i')), None);
    assert!(app.input.is_none());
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
        model: "".into(),
        launch: crate::registry::Launch::default(),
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
        model: "".into(),
        launch: crate::registry::Launch::default(),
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
    assert!(matches!(app.screen, Screen::Help { .. }));
    assert_eq!(screen_id(&app), 5, "the help overlay must own the screen");
    // Every dismiss key closes the overlay without quitting.
    for key in [Key::Char('?'), Key::Char('q'), Key::Esc, Key::CtrlC] {
        app.screen = Screen::Help { scroll: 0 };
        assert!(handle_key(&mut app, key).is_none());
        assert!(matches!(app.screen, Screen::Browse));
        assert!(!app.quit);
    }
}

/// The `?` overlay hands out its scroll through the screen that carries it.
fn help_scroll(app: &App) -> usize {
    match app.screen {
        Screen::Help { scroll } => scroll,
        _ => panic!("not on the help overlay"),
    }
}

#[test]
fn help_overlay_scrolls_by_pages_within_bounds() {
    let mut app = app_with(Screen::Help { scroll: 0 });
    // The box at 48x12 shows less than the whole table, so the scroll keys
    // have somewhere to go and `App::size` has to match the frame.
    app.size = (48, 12);
    let window = help_window(app.size.1);
    let max = max_help_scroll(&app);
    assert!(max > 0, "the 48x12 box must clip the help table");

    // One press moves exactly one window, and repeated presses stop there.
    assert!(handle_key(&mut app, Key::PageDown).is_none());
    assert_eq!(help_scroll(&app), window.min(max));
    for _ in 0..(max / window + 3) {
        assert!(handle_key(&mut app, Key::PageDown).is_none());
    }
    assert_eq!(help_scroll(&app), max, "pgdn went past the last row");
    assert!(handle_key(&mut app, Key::PageUp).is_none());
    assert_eq!(help_scroll(&app), max.saturating_sub(window));
    for _ in 0..(max / window + 3) {
        assert!(handle_key(&mut app, Key::PageUp).is_none());
    }
    assert_eq!(help_scroll(&app), 0, "pgup went past the first row");

    // Home and End park on the ends, and pressing them again changes nothing.
    assert!(handle_key(&mut app, Key::End).is_none());
    assert_eq!(help_scroll(&app), max);
    assert!(handle_key(&mut app, Key::End).is_none());
    assert_eq!(help_scroll(&app), max);
    assert!(handle_key(&mut app, Key::Home).is_none());
    assert_eq!(help_scroll(&app), 0);
    assert!(handle_key(&mut app, Key::Home).is_none());
    assert_eq!(help_scroll(&app), 0);

    assert!(!app.quit, "a scroll key quit the dashboard");
    assert_eq!(
        screen_id(&app),
        5,
        "scrolling must not change the screen id"
    );
}

#[test]
fn help_overlay_does_not_scroll_when_the_table_fits() {
    // At 100x30 the box is taller than the table: nothing to scroll.
    assert_eq!(help_window(30), HELP_ROWS.len());
    let mut app = app_with(Screen::Help { scroll: 0 });
    for key in [Key::PageDown, Key::PageUp, Key::End, Key::Home] {
        assert!(handle_key(&mut app, key).is_none());
        assert_eq!(help_scroll(&app), 0, "a table that fits scrolled");
    }
    assert!(!app.quit);
}

#[test]
fn every_way_out_of_the_help_overlay_resets_the_scroll() {
    for key in [Key::Char('?'), Key::Char('q'), Key::Esc, Key::CtrlC] {
        let mut app = app_with(Screen::Help { scroll: 0 });
        app.size = (48, 12);
        assert!(handle_key(&mut app, Key::End).is_none());
        assert!(help_scroll(&app) > 0, "fixture must scroll first");
        assert!(
            handle_key(&mut app, key.clone()).is_none(),
            "{key:?} returned an action"
        );
        assert!(
            matches!(app.screen, Screen::Browse),
            "{key:?} did not close the overlay"
        );
        assert!(!app.quit, "{key:?} quit the dashboard");
        // Reopening starts at the top: a dismissed overlay keeps no position.
        assert!(handle_key(&mut app, Key::Char('?')).is_none());
        assert_eq!(help_scroll(&app), 0, "{key:?} left a stale scroll");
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
    assert!(!app.quit && app.input.is_none());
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
    assert!(app.input.is_some());
    assert_eq!(
        handle_key(&mut app, Key::Paste("do x\nthen q".to_string())),
        Some(Action::InputPaste("do x\nthen q".to_string()))
    );
    assert!(app.input.is_some(), "a paste must not leave typing mode");
    assert_eq!(handle_key(&mut app, Key::Esc), None);
    assert!(app.input.is_none());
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
        assert_eq!(
            form.harness_idx,
            NewAgentForm::new(&Config::default()).harness_idx
        );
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

#[test]
fn the_new_form_only_offers_harnesses_installed_on_this_machine() {
    let base = app_with(Screen::Browse);
    let mut cfg = Config::default();
    for h in &mut cfg.harnesses {
        h.command = "echo".to_string();
    }
    cfg.harnesses
        .iter_mut()
        .find(|h| h.name == "codex")
        .unwrap()
        .command = "definitely-not-installed-mx".to_string();
    let app = App { cfg, ..base };
    let names: Vec<&str> = app
        .pickable_harnesses()
        .iter()
        .map(|h| h.name.as_str())
        .collect();
    assert!(names.contains(&"claude"), "{names:?}");
    assert!(!names.contains(&"codex"), "{names:?}");
}

/// The keys follow the worker typing mode was opened on, not the row number.
#[test]
fn typing_stays_on_its_worker_when_the_list_moves() {
    let mut app = filter_app(vec![worker_named("able", "running")]);
    handle_key(&mut app, Key::Char('i'));
    app.workers.insert(0, worker_named("aaa", "running"));
    assert_eq!(app.selected, 0, "the selection now names another worker");
    assert_eq!(app.typing_target().map(|w| &*w.name), Some("able"));
    let bar = strip_escapes(compose(&app, 80, 24).row(23));
    assert!(bar.contains("TYPING → able"), "no typing banner: {bar:?}");
}

#[test]
fn typing_drops_keys_until_escape_once_its_worker_is_gone() {
    let mut app = filter_app(vec![worker_named("able", "running")]);
    handle_key(&mut app, Key::Char('i'));
    // Same name, another incarnation: not the worker the user was typing to.
    app.workers[0].incarnation = "0123".into();
    for key in [Key::Char('d'), Key::Char('q'), Key::Enter, Key::CtrlC] {
        assert_eq!(handle_key(&mut app, key.clone()), None, "{key:?} acted");
    }
    assert!(!app.quit && matches!(app.screen, Screen::Browse));
    let bar = strip_escapes(compose(&app, 80, 24).row(23));
    assert!(bar.contains("TYPING STOPPED"), "{bar:?}");
    handle_key(&mut app, Key::Esc);
    assert!(app.input.is_none());
}

#[test]
fn alt_and_a_key_is_forwarded_when_typing_and_ignored_in_browse() {
    let alt = Key::Alt(Box::new(Key::Char('d')));
    let mut app = filter_app(vec![worker_named("able", "running")]);
    assert_eq!(handle_key(&mut app, alt.clone()), None);
    handle_key(&mut app, Key::Char('i'));
    assert_eq!(handle_key(&mut app, alt.clone()), Some(Action::Input(alt)));
    assert!(app.input.is_some());
}

#[test]
fn a_shrunk_window_does_not_turn_typed_text_into_a_quit() {
    let mut app = filter_app(vec![worker_named("able", "running")]);
    handle_key(&mut app, Key::Char('i'));
    app.size = (40, 10);
    assert_eq!(handle_key(&mut app, Key::Char('q')), None);
    assert!(app.input.is_some());
    assert_eq!(handle_key(&mut app, Key::Esc), None);
    assert!(app.input.is_none());
    assert_eq!(handle_key(&mut app, Key::Char('q')), Some(Action::Quit));
}

/// Closing a lead closes its team: the dialogs say so, and only `y` does it.
#[test]
fn closing_a_lead_names_its_descendants_and_needs_a_y() {
    let mut kids: Vec<_> = ["a", "b", "c", "d"]
        .map(|name| crate::registry::Worker {
            parent: "lead".into(),
            ..worker_named(name, "running")
        })
        .into();
    kids[3].parent = "c".into();
    let mut app = filter_app(vec![worker_named("lead", "running")]);
    app.workers.append(&mut kids);
    for (screen, verb) in [
        (Screen::ConfirmKill("lead".into()), "closes"),
        (Screen::ConfirmDelete("lead".into()), "deletes"),
    ] {
        app.screen = screen;
        let text = strip_escapes(&frame_text(&app, 100, 30, false));
        assert!(
            text.contains(&format!("Also {verb} its 4 descendants: a, b, ")),
            "{text}"
        );
        assert_rows_exact(&app, "descendants", 48, 12);
        assert_eq!(handle_key(&mut app, Key::Enter), None);
        assert!(!matches!(app.screen, Screen::Browse), "Enter confirmed");
    }
    app.screen = Screen::ConfirmKill("lead".into());
    assert_eq!(
        handle_key(&mut app, Key::Char('y')),
        Some(Action::Kill("lead".into()))
    );
    app.screen = Screen::ConfirmKill("d".into());
    assert_eq!(
        handle_key(&mut app, Key::Enter),
        Some(Action::Kill("d".into())),
        "a worker without descendants still closes on Enter"
    );
}
