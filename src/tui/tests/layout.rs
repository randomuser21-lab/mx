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
        prime_session_file: None,
        prime_session_id: None,
        mx_tools: None,
        model: "".into(),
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
    let app = app_with(Screen::Help);
    for (width, height) in [(48, 12), (80, 24), (100, 30), (200, 50)] {
        let frame = compose(&app, width, height);
        let plain: Vec<String> = frame.rows().iter().map(|row| strip_escapes(row)).collect();
        for row in &plain {
            assert!(
                crate::util::display_width(row) <= width,
                "row wider than the frame at {}x{}: {:?}",
                width,
                height,
                row
            );
        }
        assert!(
            plain.iter().any(|row| row.contains("keys")),
            "title missing at {}x{}",
            width,
            height
        );
        if height >= 20 {
            assert!(
                plain.iter().any(|row| row.contains("filter the list")),
                "filter hint missing at {}x{}",
                width,
                height
            );
        }
    }
}

/// A panel column and the panels overlay are rows like any other: each one
/// must carry exactly the frame width, or a wider previous frame shows
/// through the gap.
#[test]
fn panel_rows_are_exactly_the_frame_width() {
    fn panels_app(screen: Screen) -> App {
        let mut app = app_with(screen);
        app.panels = vec![
            crate::plugin::PanelData {
                name: "demo".into(),
                title: "demo panel".into(),
                lines: (0..8).map(|n| format!("line {n}")).collect(),
                error: None,
            },
            crate::plugin::PanelData {
                name: "broken".into(),
                title: "broken".into(),
                lines: Vec::new(),
                error: Some("exit 3".into()),
            },
        ];
        app
    }
    for (width, height) in [(48, 12), (80, 20), (100, 30), (150, 40)] {
        assert_rows_exact(&panels_app(Screen::Browse), "panels column", width, height);
        assert_rows_exact(&panels_app(Screen::Panels), "panels overlay", width, height);
    }
    let overlay = compose(&panels_app(Screen::Panels), 100, 30);
    let text: String = (0..30).map(|row| strip_escapes(overlay.row(row))).collect();
    assert!(text.contains("demo panel"), "panel title missing:\n{text}");
    assert!(text.contains("exit 3"), "panel error missing:\n{text}");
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
        ("help", app_with(Screen::Help)),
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