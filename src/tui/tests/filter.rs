//! Filter matching, the shown-set, and moving the selection over it.

use super::*;

#[test]
fn filter_matches_each_field_case_insensitively() {
    // One worker per field: name, harness, status, task.
    let mut app = filter_app(vec![
        worker_named("Alpha", "running"),
        crate::registry::Worker {
            incarnation: "".into(),
            harness: "Claude".into(),
            ..worker_named("beta", "done")
        },
        crate::registry::Worker {
            incarnation: "".into(),
            status: "ERROR".into(),
            ..worker_named("gamma", "done")
        },
        crate::registry::Worker {
            incarnation: "".into(),
            task: "Fix the LoGiN flow".into(),
            ..worker_named("delta", "done")
        },
    ]);
    for needle in ["alpha", "CLAUDE", "error", "login"] {
        app.filter = Field::new(needle);
        let shown = shown_indices(&app).expect("filter active");
        assert_eq!(shown.len(), 1, "needle {needle:?} should match one row");
    }
    // No match: the shown set is empty, and the filter state still
    // composes without panicking.
    app.filter = Field::new("zzz-nothing");
    assert!(shown_indices(&app).unwrap().is_empty());
    let frame = frame_text(&app, 100, 30, false);
    assert!(frame.contains("no workers match"));
}

#[test]
fn filter_folds_unicode_in_free_text_task() {
    // `task` is free text: an accented or uppercase non-ASCII needle must
    // still match, which ASCII-only folding would miss.
    let mut app = filter_app(vec![
        crate::registry::Worker {
            incarnation: "".into(),
            task: "Corriger le bug ÉNORME".into(),
            ..worker_named("delta", "done")
        },
        worker_named("epsilon", "done"),
    ]);
    for needle in ["énorme", "ÉNORME", "bug énorme"] {
        app.filter = Field::new(needle);
        let shown = shown_indices(&app).expect("filter active");
        assert_eq!(shown.len(), 1, "needle {needle:?} should match the task");
        assert_eq!(shown[0], 0);
    }
}

#[test]
fn empty_filter_shows_every_worker() {
    let mut app = filter_app(vec![
        worker_named("Alpha", "running"),
        worker_named("beta", "done"),
    ]);
    app.filter = Field::new("");
    assert!(
        shown_indices(&app).is_none(),
        "no allocation without a filter"
    );
}

#[test]
fn selection_follows_the_same_record_while_visible() {
    let mut app = filter_app(vec![
        worker_named("alpha", "running"),
        worker_named("beta", "running"),
        worker_named("gamma", "running"),
    ]);
    app.selected = 1; // beta
    app.filter = Field::new("b");
    snap_selection(&mut app);
    assert_eq!(app.selected, 1, "beta still matches and must stay selected");
}

#[test]
fn selection_clamps_into_the_shown_set_when_hidden() {
    let mut app = filter_app(vec![
        worker_named("alpha", "done"),
        worker_named("beta", "done"),
        worker_named("gamma", "done"),
    ]);
    app.selected = 0; // alpha, filtered out by "b"
    app.filter = Field::new("b");
    snap_selection(&mut app);
    assert_eq!(app.selected, 1, "must snap to the next shown row, beta");

    // The visible set shrinks further: only gamma remains.
    app.filter = Field::new("g");
    snap_selection(&mut app);
    assert_eq!(app.selected, 2);

    // Nothing is shown: the selection stays in bounds and the list shows
    // the no-match hint.
    app.filter = Field::new("zzz");
    snap_selection(&mut app);
    assert!(app.selected < app.workers.len());
}

#[test]
fn slash_opens_the_prompt_and_keys_edit_it() {
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    assert!(handle_key(&mut app, Key::Char('/')).is_none());
    assert!(app.filtering);
    assert_eq!(screen_id(&app), 6, "the prompt must own the screen");
    assert!(handle_key(&mut app, Key::Char('a')).is_none());
    assert!(handle_key(&mut app, Key::Char('B')).is_none());
    assert_eq!(app.filter.text, "aB");
    assert!(handle_key(&mut app, Key::Backspace).is_none());
    assert_eq!(app.filter.text, "a");
    // Enter keeps the filter applied and returns to Browse.
    assert!(handle_key(&mut app, Key::Enter).is_none());
    assert!(!app.filtering);
    assert_eq!(app.filter.text, "a");
    assert_eq!(screen_id(&app), 7, "an applied filter reflows the list");
    // Esc clears it and leaves the prompt.
    assert!(handle_key(&mut app, Key::Char('/')).is_none());
    assert!(handle_key(&mut app, Key::Esc).is_none());
    assert!(!app.filtering);
    assert_eq!(app.filter.text, "");
    assert_eq!(screen_id(&app), 0);
}

#[test]
fn filter_states_have_distinct_screen_ids() {
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    assert_eq!(screen_id(&app), 0);
    app.filter = Field::new("a");
    assert_eq!(screen_id(&app), 7);
    app.filtering = true;
    assert_eq!(screen_id(&app), 6);
}

#[test]
fn a_list_change_never_lets_a_key_act_on_a_hidden_worker() {
    let mut app = filter_app(vec![
        worker_named("alpha", "done"),
        worker_named("beta", "done"),
        worker_named("gamma", "done"),
    ]);
    app.filter = Field::new("g");
    snap_selection(&mut app);
    assert_eq!(app.selected, 2, "gamma is the only match");

    // A refresh inserts a matching worker ahead of the selection. The stored
    // index now names beta, which the filter hides; the shown set is [0, 3].
    app.workers.insert(0, worker_named("gamma-two", "done"));
    assert_eq!(app.workers[app.selected].name.as_ref(), "beta");
    assert_eq!(shown_indices(&app).unwrap(), vec![0, 3]);

    // Any Browse action must snap onto a visible row first: Enter has to
    // attach to gamma, never to the hidden worker the stale index names.
    let action = handle_key(&mut app, Key::Enter);
    assert!(
        matches!(&action, Some(Action::Open(session)) if session == "mx-gamma"),
        "Enter acted on a hidden worker: {action:?}"
    );
}

#[test]
fn rebuilding_the_tree_cache_keeps_the_highlight_on_a_visible_row() {
    let mut app = filter_app(vec![
        worker_named("alpha", "done"),
        worker_named("beta", "done"),
        worker_named("gamma", "done"),
    ]);
    app.filter = Field::new("g");
    snap_selection(&mut app);
    // The list changed under the applied filter, as it does on a refresh.
    app.workers.insert(0, worker_named("gamma-two", "done"));
    rebuild_tree_cache(&mut app);
    assert_eq!(app.workers[app.selected].name.as_ref(), "gamma");

    let frame = compose(&app, 80, 24);
    let rows: Vec<String> = (0..24).map(|row| strip_escapes(frame.row(row))).collect();
    let highlighted = rows.iter().find(|row| row.contains('▌')).unwrap();
    assert!(
        highlighted.contains("gamma"),
        "the selection bar is on a hidden row: {highlighted:?}"
    );
}

#[test]
fn navigation_moves_over_the_shown_set_only() {
    let mut app = filter_app(vec![
        worker_named("able", "done"),
        worker_named("baker", "done"),
        worker_named("cold", "done"),
    ]);
    app.filter = Field::new("a"); // able and baker match
    app.selected = 0;
    handle_key(&mut app, Key::Down);
    assert_eq!(app.selected, 1, "down moves to baker");
    handle_key(&mut app, Key::Up);
    assert_eq!(app.selected, 0);
    handle_key(&mut app, Key::Char('G'));
    assert_eq!(app.selected, 1, "G jumps to the last shown row");
    handle_key(&mut app, Key::Char('g'));
    assert_eq!(app.selected, 0, "g jumps to the first shown row");
}

#[test]
fn a_filter_without_a_match_leaves_nothing_to_act_on() {
    let mut app = filter_app(vec![worker_named("alpha", "done")]);
    app.filter = Field::new("zzz");
    for key in ['i', 'o', 'r', 'd', 'P', 'x', 'X'] {
        assert_eq!(handle_key(&mut app, Key::Char(key)), None, "{key} acted");
        assert!(matches!(app.screen, Screen::Browse) && app.input.is_none());
    }
    assert_eq!(handle_key(&mut app, Key::Enter), None);
    // The hint on screen says so.
    assert_eq!(handle_key(&mut app, Key::Esc), None);
    assert!(app.filter.text.is_empty());
}

#[test]
fn the_filter_reads_the_status_the_row_shows() {
    let mut idle = worker_named("alpha", "running");
    idle.idle = true;
    let mut app = filter_app(vec![idle]);
    app.filter = Field::new("waiting");
    assert_eq!(shown_indices(&app).unwrap(), vec![0]);
}
