//! Layout invariants: boxes keep their sides, overlays fit the frame, and every
//! composed row is exactly the frame width whatever hostile text it carries.

use super::*;

#[test]
fn restart_confirm_renders_without_touching_the_action() {
    let app = app_with(Screen::ConfirmRestart("old".to_string()));
    let frame = frame_text(&app, 100, 30, true);
    assert!(frame.contains("Restart"));
    assert!(frame.contains("old"));
}

/// Every row of a box must carry its own sides. A dialog whose text rows
/// were stamped without them looked like a box with the middle punched
/// out, which is exactly what the missing sides looked like on screen.
#[test]
fn every_box_row_keeps_its_sides() {
    let mut app = app_with(Screen::Browse);
    app.workers.push(crate::registry::Worker {
        incarnation: "".into(),
        name: "review".into(),
        harness: "omp".into(),
        task: "check the diff".into(),
        dir: std::path::PathBuf::from("/tmp/project").into(),
        session: "mx-review".into(),
        created: 1,
        updated: 1,
        status: "running".into(),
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
    });
    for screen in [
        Screen::ConfirmKill("review".into()),
        Screen::ConfirmRestart("review".into()),
        Screen::ConfirmDelete("review".into()),
    ] {
        app.screen = screen;
        let frame = compose(&app, 100, 30);
        // The dialog is 9 rows tall, centred, and its sides are the only
        // vertical bars on screen: the panes are not drawn under it.
        let sides = frame
            .rows()
            .iter()
            .filter(|row| row.matches('│').count() == 2)
            .count();
        assert_eq!(
            sides,
            7,
            "six body rows plus the title row: {:?}",
            frame.rows()
        );
    }
}

#[test]
fn help_overlay_renders_within_the_frame_at_all_sizes() {
    let app = app_with(Screen::Help { scroll: 0 });
    for (width, height) in [(48, 12), (80, 24), (100, 30), (200, 50)] {
        let frame = compose(&app, width, height);
        let plain: Vec<String> = frame.rows().iter().map(|row| strip_escapes(row)).collect();
        for row in &plain {
            assert!(
                crate::util::display_width(row) <= width,
                "row wider than the frame at {width}x{height}: {row:?}"
            );
        }
        assert!(
            plain.iter().any(|row| row.contains("keys")),
            "title missing at {width}x{height}"
        );
        if height >= 20 {
            assert!(
                plain.iter().any(|row| row.contains("filter the list")),
                "filter hint missing at {width}x{height}"
            );
        }
    }
}

/// The help table is taller than a small terminal. The box used to clip its
/// tail for good, because nothing scrolled: this pins that the windowed box
/// starts at the top, says there is more, and that `End` reaches the last key
/// the table lists.
#[test]
fn help_overlay_scrolls_to_the_last_key_on_a_short_terminal() {
    for (width, height) in [(48, 12), (80, 15)] {
        let mut app = app_with(Screen::Help { scroll: 0 });
        // The keys read `App::size`, the painter the frame it is handed: both
        // have to name the same terminal or the test scrolls a different box.
        app.size = (width, height);
        let rows = |app: &App| -> Vec<String> {
            compose(app, width, height)
                .rows()
                .iter()
                .map(|row| strip_escapes(row))
                .collect()
        };
        let top = rows(&app);
        let shown = HELP_ROWS
            .iter()
            .filter(|(_, meaning)| top.iter().any(|row| row.contains(meaning)))
            .count();
        assert!(
            shown < HELP_ROWS.len(),
            "{width}x{height} drew the whole table: {top:?}"
        );
        assert!(
            !top.iter().any(|row| row.contains("quit the dashboard")),
            "an out-of-window row was drawn at {width}x{height}: {top:?}"
        );
        assert!(
            top.iter().any(|row| row.contains("pgup/pgdn")),
            "the clipped box does not say how to scroll at {width}x{height}: {top:?}"
        );
        assert_rows_exact(&app, "help top", width, height);

        assert!(handle_key(&mut app, Key::End).is_none());
        let bottom = rows(&app);
        assert!(
            bottom.iter().any(|row| row.contains("quit the dashboard")),
            "end never reached the last key at {width}x{height}: {bottom:?}"
        );
        assert_rows_exact(&app, "help end", width, height);
        // Scrolling is a repaint of the overlay, not a screen change: a new id
        // would clear the screen and flash on every page press.
        assert_eq!(screen_id(&app), 5, "scrolling changed the id");
    }
}

/// At 100x30 the box is taller than the table: every key is drawn, and the
/// box's own action line must not claim there is something to scroll to.
#[test]
fn help_overlay_does_not_announce_scrolling_when_the_table_fits() {
    let app = app_with(Screen::Help { scroll: 0 });
    let plain: Vec<String> = compose(&app, 100, 30)
        .rows()
        .iter()
        .map(|row| strip_escapes(row))
        .collect();
    for (key, meaning) in HELP_ROWS {
        assert!(
            plain
                .iter()
                .any(|row| row.contains(key) && row.contains(meaning)),
            "{key:?} missing at 100x30: {plain:?}"
        );
    }
    // Only the box rows are the claim: the footer bar advertises the scroll
    // keys on every help frame, which is fine.
    assert!(
        !plain
            .iter()
            .filter(|row| row.contains('│'))
            .any(|row| row.contains("pgup/pgdn")),
        "the box claims scrolling with nothing to scroll: {plain:?}"
    );
    assert_rows_exact(&app, "help full", 100, 30);
}

#[test]
fn every_row_is_exactly_the_frame_width() {
    // One worker per hostile shape: wide CJK, an emoji, a tab and a
    // combining accent in the name, and the same again in the task.
    let mut wide = worker_named("中文 name 🚀 tab\there", "error");
    // Tabs, a bare `\r`, a vertical tab, a form feed and a CSI that the
    // sanitizer has to strip: each of them moves the cursor in ways column
    // arithmetic cannot predict, so none may survive into a row.
    wide.task = "task 中文 🚀 tab\there \r vt\x0bff\x0c csi\x1b[2J e\u{301} accent".into();
    wide.harness = "héllo".into();
    // Clusters whose rendered width differs from the sum of their code
    // points: a VS16 emoji, a ZWJ family and a flag pair.
    wide.objective = "❤️ 👨‍👩 🇫🇷".into();
    let mut browse = filter_app(vec![worker_named("alpha", "running"), wide]);
    browse.toast = Some(("a fairly long warning message for the toast".to_string(), 0));
    // A badge rides in the same row as the name and the right column, so
    // the fixture carries one on each row: a plain name and the hostile
    // one, which leaves the least room for both.
    browse.feed.insert("alpha".to_string(), 12);
    // A hostile result on the selected row: wide clusters in the summary and
    // the artifact must not push the row past the frame width.
    browse.results = [result_of(
        "alpha",
        false,
        "中文 🚀 tab\there \x1b[2J e\u{301} accent",
        "❤️ 👨‍👩 🇫🇷 /tmp/中文",
    )]
    .into_iter()
    .collect();
    browse
        .feed
        .insert("中文 name 🚀 tab\there".to_string(), 1234);
    let mut filtering = filter_app(vec![worker_named("alpha", "running")]);
    filtering.filtering = true;
    filtering.filter = Field::new("alp");
    let mut applied = filter_app(vec![
        worker_named("alpha", "running"),
        worker_named("beta", "done"),
    ]);
    applied.filter = Field::new("alpha");
    let mut empty = filter_app(vec![worker_named("alpha", "running")]);
    empty.filter = Field::new("nothing-matches");
    let new_form = app_with(Screen::New(NewAgentForm::new(&Config::default())));
    let cases: Vec<(&str, App)> = vec![
        ("browse", browse),
        ("filter prompt", filtering),
        ("filter applied", applied),
        ("filter empty", empty),
        ("help", app_with(Screen::Help { scroll: 0 })),
        ("new form", new_form),
        // Confirm titles are built with `push`, the trusted path, from a
        // worker name: the dialog must survive clusters whose rendered
        // width differs from their code points.
        (
            "restart confirm",
            app_with(Screen::ConfirmRestart("中文 🚀 ❤️ 👨‍👩 🇫🇷".to_string())),
        ),
        (
            "kill confirm",
            app_with(Screen::ConfirmKill("alpha".to_string())),
        ),
        (
            "delete confirm",
            app_with(Screen::ConfirmDelete("中文 🚀 ❤️ 👨‍👩 🇫🇷".to_string())),
        ),
    ];
    for (label, app) in &cases {
        for (width, height) in [(40, 10), (48, 12), (80, 24), (150, 40), (200, 50)] {
            assert_rows_exact(app, label, width, height);
        }
    }
}

#[test]
fn a_long_name_cannot_erase_the_status_word() {
    let mut app = app_with(Screen::Browse);
    app.workers = vec![worker_named(&"n".repeat(60), "running")];
    let frame = compose(&app, 48, 12);
    let mut seen = false;
    for row in 0..12 {
        let text = strip_escapes(frame.row(row));
        if text.contains("running") {
            seen = true;
            assert!(
                crate::util::display_width(&text) <= 48,
                "row {row} is {} wide with the status kept: {text:?}",
                crate::util::display_width(&text)
            );
        }
    }
    assert!(
        seen,
        "a 60-character name pushed `running` off a 48-wide row"
    );
}

/// TUI-02: a deep tree chain at the minimum 48x12 size. The guides
/// alone (`1 + 3*depth + …`) fill the frame from depth ~14, leaving no
/// room for the name or the status word appended after them; the row
/// must clip at the frame width instead of wrapping past it. Depth 0
/// was the only shape the older tests exercised.
#[test]
fn a_deep_chain_at_48_cols_never_exceeds_the_frame() {
    for depth in 0..=20usize {
        let mut workers = Vec::new();
        for i in 0..=depth {
            let mut w = worker_named(&format!("w{i}"), "running");
            w.parent = if i == 0 {
                "".into()
            } else {
                format!("w{}", i - 1).into()
            };
            workers.push(w);
        }
        let mut app = filter_app(workers);
        // Select the deepest worker so its row is in the visible window.
        app.selected = depth;
        let frame = compose(&app, 48, 12);
        for row in 0..12 {
            let plain = strip_escapes(frame.row(row));
            let got = display_width(&plain);
            assert!(
                got <= 48,
                "depth {depth} row {row} is {got} wide at 48 cols: {plain:?}"
            );
        }
        assert_rows_exact(&app, &format!("deep chain depth {depth}"), 48, 12);
    }
}

/// The new-worker form asks for a name, a harness, a model and a task — and
/// nothing else: the box is two rows shorter than the form that still offered
/// a tool policy.
#[test]
fn the_new_form_asks_for_four_fields() {
    let app = app_with(Screen::New(NewAgentForm::new(&Config::default())));
    // Its own documented minimum, then a roomy terminal.
    for (width, height) in [(50, 21), (80, 24), (120, 40)] {
        let frame = compose(&app, width, height);
        let all: String = (0..height)
            .map(|row| strip_escapes(frame.row(row)))
            .collect::<Vec<_>>()
            .join("\n");
        for label in ["name", "harness", "model", "task"] {
            assert!(
                all.contains(label),
                "the {label} field is missing at {width}x{height}: {all}"
            );
        }
        for gone in ["mx tools", "parent-only", "tool policy"] {
            assert!(
                !all.contains(gone),
                "the form still offers {gone:?} at {width}x{height}: {all}"
            );
        }
        assert_rows_exact(&app, "new form", width, height);
    }
}

/// The selected row takes two lines. With the selection near the end, that
/// second line used to push the last workers out of the pane for good.
#[test]
fn the_end_of_a_long_list_stays_visible() {
    let mut app = filter_app(
        (0..40)
            .map(|n| worker_named(&format!("w{n:02}"), "running"))
            .collect(),
    );
    for selected in [30, 37, 38, 39] {
        app.selected = selected;
        let text = strip_escapes(&frame_text(&app, 80, 24, false));
        assert!(text.contains(&format!("w{selected} ")), "{text}");
        if selected > 36 {
            assert!(text.contains("w39 "), "w39 hidden at {selected}: {text}");
        }
    }
}
