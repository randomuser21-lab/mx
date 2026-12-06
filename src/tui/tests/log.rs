//! The log overlay: the tail window it shows, its screen id, and scrolling.

use super::*;

#[test]
fn the_log_overlay_shows_the_tail_of_the_file() {
    let app = log_app(200, (80, 24));
    let available = log_window(&app);
    assert!(available > 0 && available < 200);
    let frame = compose(&app, 80, 24);
    let rows: Vec<String> = (0..24).map(|row| strip_escapes(frame.row(row))).collect();
    let text = rows.join("\n");
    assert!(text.contains("mx.log"), "no box title: {text}");
    assert!(
        text.contains("line 200"),
        "the newest line must be on screen: {text}"
    );
    assert!(text.contains("of 200"), "no window readout: {text}");
    assert!(
        text.contains(&format!("{}-200 of 200", 200 - available + 1)),
        "tail window is wrong: {text}"
    );
    // Oldest lines are off screen until the view is parked there.
    assert!(
        !text.contains("line 1 "),
        "the tail shows the oldest line: {text}"
    );
    let mut parked = log_app(200, (80, 24));
    scroll_log_start(&mut parked);
    let frame = compose(&parked, 80, 24);
    let parked_text: String = (0..24)
        .map(|row| strip_escapes(frame.row(row)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        parked_text.contains("line 1 "),
        "home does not reach the start"
    );
    assert!(parked_text.contains(&format!("1-{} of 200", available)));
}

#[test]
fn the_log_overlay_dismisses_without_quitting() {
    for key in [Key::Char('L'), Key::Esc, Key::Char('q'), Key::CtrlC] {
        let mut app = log_app(20, (80, 24));
        app.quit = false;
        let action = handle_key(&mut app, key);
        assert!(action.is_none(), "{:?} returned an action", key);
        assert!(
            matches!(app.screen, Screen::Browse),
            "{:?} did not close",
            key
        );
        assert!(!app.quit, "{:?} quit the dashboard", key);
        assert!(app.log.is_empty(), "{:?} kept the log text", key);
    }
}

#[test]
fn the_log_overlay_has_its_own_screen_id() {
    let browse = app_with(Screen::Browse);
    let help = app_with(Screen::Help);
    let log = app_with(Screen::Log);
    let ids = [screen_id(&browse), screen_id(&help), screen_id(&log)];
    assert_ne!(ids[2], ids[0], "the log must clear the screen on open");
    assert_ne!(ids[2], ids[1], "the log must not share the help id");
    // Opening and closing are the only transitions that matter, and both
    // change the id: the loop clears whenever it differs from the last one.
}

#[test]
fn the_log_overlay_is_exactly_the_frame_width() {
    // A poisoned log: an escape sequence, CJK, a tab, and a line far wider
    // than any terminal. The box clips all of them.
    let mut app = app_with(Screen::Log);
    app.log = vec![
        "2026-11-15T14:57:06Z error cli \x1b[2J\x1b[31mred\x1b[0m 中文 🚀 tab\there"
            .to_string(),
        format!("2026-11-15T14:57:07Z warn tmux {}", "x".repeat(4000)),
        "2026-11-15T14:57:08Z warn cli ❤️ 👨‍👩 🇫🇷".to_string(),
    ];
    for (width, height) in [(48, 12), (80, 24), (150, 40), (200, 50)] {
        app.size = (width, height);
        assert_rows_exact(&app, "log overlay", width, height);
    }
    let frame = compose(&app, 150, 40);
    let text: String = (0..40)
        .map(|row| strip_escapes(frame.row(row)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("中文 🚀"), "wide text vanished: {text}");
    assert!(text.contains("tab    here"), "tab was not expanded: {text}");
}

#[test]
fn an_empty_log_says_so_instead_of_drawing_a_blank_box() {
    let mut app = app_with(Screen::Log);
    app.size = (80, 24);
    let frame = compose(&app, 80, 24);
    let text: String = (0..24)
        .map(|row| strip_escapes(frame.row(row)))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("mx.log"), "no box title: {text}");
    assert!(text.contains("Nothing logged yet"), "no hint: {text}");
    assert_rows_exact(&app, "empty log", 80, 24);
}

#[test]
fn log_scrolling_clamps_at_both_ends() {
    let mut app = log_app(200, (80, 24));
    let window = log_window(&app);
    let max = max_log_scroll(&app);
    assert!(max > window, "fixture must be longer than the box");
    for _ in 0..(max / window + 3) {
        handle_key(&mut app, Key::PageUp);
    }
    assert_eq!(app.log_scroll, max);
    for _ in 0..(max / window + 3) {
        handle_key(&mut app, Key::PageDown);
    }
    assert_eq!(app.log_scroll, 0);
    handle_key(&mut app, Key::Home);
    assert_eq!(app.log_scroll, max, "home parks on the oldest line");
    handle_key(&mut app, Key::End);
    assert_eq!(app.log_scroll, 0, "end returns to the newest line");
    // A short log does not scroll and does not advertise scrolling.
    let mut short = log_app(3, (80, 24));
    assert!(!log_scrollable(&short));
    handle_key(&mut short, Key::PageUp);
    assert_eq!(short.log_scroll, 0);
    assert!(!footer_keys(&short, 200).contains("pgup"));
}