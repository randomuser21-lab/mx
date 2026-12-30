//! Frame composition and painting: row coverage, the diff, wrapping, and the
//! sanitising that keeps external text from injecting escape sequences.

use super::*;

/// Counts Rust allocations on the calling thread so the paint test can prove
/// an unchanged frame costs nothing, not just that it writes no bytes. Each
/// test runs on its own thread; the thread-local keeps this probe out of the
/// other tests in the lib binary.
mod alloc_probe {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCS: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) struct Counting;

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            ALLOCS.with(|c| c.set(c.get() + 1));
            System.alloc(layout)
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            System.dealloc(ptr, layout);
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            ALLOCS.with(|c| c.set(c.get() + 1));
            System.realloc(ptr, layout, new_size)
        }
    }

    #[global_allocator]
    static ALLOC: Counting = Counting;

    pub(crate) fn count() -> usize {
        ALLOCS.with(Cell::get)
    }
}

#[test]
fn place_never_erases_beyond_the_written_text() {
    let mut buf = String::new();
    place(&mut buf, 4, 3, "short");
    assert_eq!(buf, "\x1b[4;3Hshort");
    // Row addresses above 9 must not be formatted with a `format!` pass.
    let mut big = String::new();
    place(&mut big, 120, 400, "x");
    assert_eq!(big, "\x1b[120;400Hx");
}

#[test]
fn every_frame_row_covers_its_width() {
    // A row the composer never writes stays an empty string, and paint
    // turns that into a bare cursor move: whatever a previous, wider frame
    // left there survives. Every row of a composed frame must therefore
    // carry its full width.
    let mut app = app_with(Screen::Browse);
    app.workers = vec![
        worker_named("alpha", "running"),
        worker_named("beta", "waiting"),
        worker_named("gamma", "done"),
        worker_named("delta", "error"),
        worker_named("epsilon", "running"),
    ];
    app.workers[1].parent = "alpha".into();
    for (width, height) in [(48, 12), (80, 20), (100, 30), (150, 40)] {
        let frame = compose(&app, width, height);
        for row in 0..height {
            let text = frame.row(row);
            assert!(!text.is_empty(), "{width}x{height} row {row} is empty");
            let visible = crate::util::display_width(&strip_escapes(text));
            assert!(
                visible <= width,
                "{width}x{height} row {row} is {visible} wide: {text:?}"
            );
        }
    }
}

#[test]
fn a_too_small_frame_blank_fills_every_row() {
    let app = app_with(Screen::Browse);
    // Shrinking onto a too-small terminal used to leave the previous
    // frame's cells behind: an empty row is only a cursor move, not an
    // erase, so every row must carry the frame's full width of blanks.
    for (width, height) in [(40, 20), (47, 12), (30, 6), (48, 11)] {
        let frame = compose(&app, width, height);
        for row in 0..height {
            let text = frame.row(row);
            assert!(!text.is_empty(), "{width}x{height} row {row} is empty");
            assert_eq!(
                crate::util::display_width(&strip_escapes(text)),
                width,
                "{width}x{height} row {row} width"
            );
        }
        assert!(frame.row(1.min(height - 1)).contains("need 48x12"));
    }
}

#[test]
fn paint_only_rewrites_changed_rows() {
    let app = app_with(Screen::Browse);
    let first = compose(&app, 80, 24);
    let mut out = String::new();
    paint(&first, None, &mut out);
    assert_eq!(out.matches(";1H").count(), 24, "first paint writes it all");
    let mut idle = String::with_capacity(256);
    let before = alloc_probe::count();
    let _sanity = String::with_capacity(64);
    assert!(
        alloc_probe::count() > before,
        "the allocation probe must be wired up"
    );
    let before = alloc_probe::count();
    paint(&first, Some(&first), &mut idle);
    assert_eq!(
        alloc_probe::count(),
        before,
        "an identical frame must allocate nothing"
    );
    assert!(idle.is_empty(), "an identical frame must write nothing");
    let mut second = compose(&app, 80, 24);
    second.put(5, "changed".to_string());
    let mut delta = String::new();
    paint(&second, Some(&first), &mut delta);
    assert_eq!(delta.matches(";1H").count(), 1, "only the changed row");
    assert!(delta.contains("changed"));
}

#[test]
fn orchestrator_name_cannot_break_the_header_row() {
    // The right-hand header label is appended after `Line::finish`, so it
    // bypasses `push_display`. Sanitizing it with the line-preserving helper
    // left a `\n` inside the row, which `paint` emitted as a raw newline:
    // the rest of the label drew on the next row and left debris behind.
    let mut app = app_with(Screen::Browse);
    app.orchestrator = "lead\nagent".into();
    let frame = compose(&app, 80, 24);
    assert!(
        !frame.row(0).contains('\n'),
        "header row holds a raw newline: {:?}",
        frame.row(0)
    );
    assert!(
        strip_escapes(frame.row(0)).contains("lead agent"),
        "the flattened name is missing from the header"
    );
    let mut out = String::new();
    paint(&frame, None, &mut out);
    assert!(!out.contains('\n'), "paint emitted a raw newline: {out:?}");
}

#[test]
fn external_strings_cannot_inject_escape_sequences() {
    let mut app = app_with(Screen::Browse);
    app.workers.push(crate::registry::Worker {
        incarnation: "".into(),
        name: "evil".into(),
        harness: "omp".into(),
        task: "x\x1b[2Jy\u{9b}2J".into(),
        dir: std::path::PathBuf::from("/tmp/\x1b]8;;http://x\x07").into(),
        session: "mx-evil".into(),
        created: 0,
        updated: 0,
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
    // A task carrying only C1 controls (no ESC) takes the ASCII fast-path
    // on its own: the 8-bit CSI U+009B and NEL U+0085 must still be
    // stripped, proving the fast-path is ASCII-only.
    app.workers.push(crate::registry::Worker {
        incarnation: "".into(),
        name: "c1".into(),
        harness: "omp".into(),
        task: "\u{9b}2J\u{85}".into(),
        dir: std::path::PathBuf::from("/tmp").into(),
        session: "mx-c1".into(),
        created: 0,
        updated: 0,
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
    let frame = frame_text(&app, 100, 30, false);
    // Our own styling uses ESC, so look for the injected payloads only.
    assert!(!frame.contains("\x1b[2J"), "CSI injection survived");
    assert!(!frame.contains("\u{9b}"), "C1 CSI injection survived");
    assert!(!frame.contains("\u{85}"), "C1 NEL injection survived");
    assert!(!frame.contains("http://x"), "OSC payload survived");
    assert!(!frame.contains('\x07'), "BEL survived");
}

#[test]
fn task_is_visible_at_common_heights() {
    let mut app = app_with(Screen::Browse);
    app.workers.push(crate::registry::Worker {
        incarnation: "".into(),
        name: "w".into(),
        harness: "omp".into(),
        task: "visible task text".into(),
        dir: std::path::PathBuf::from("/tmp").into(),
        session: "mx-w".into(),
        created: 0,
        updated: 0,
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
    for height in [18, 19, 20, 24] {
        let frame = frame_text(&app, 100, height, false);
        assert!(
            frame.contains("visible task text"),
            "task missing at height {height}"
        );
    }
}

#[test]
fn the_list_header_counts_objectives() {
    let mut app = app_with(Screen::Browse);
    app.workers.push(crate::registry::Worker {
        incarnation: "".into(),
        name: "w".into(),
        harness: "omp".into(),
        task: "x".into(),
        dir: std::path::PathBuf::from("/tmp").into(),
        session: "mx-w".into(),
        created: 0,
        updated: 0,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        model: "".into(),
        launch: crate::registry::Launch::default(),
        objective: "de-risk-mx".into(),
        health: crate::worker::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    });
    let frame = frame_text(&app, 100, 30, false);
    let plain = strip_escapes(&frame);
    assert!(
        plain.contains("1 objective"),
        "the list header must count the objectives\n{plain}"
    );
}

#[test]
fn toast_survives_narrow_terminals() {
    let mut app = app_with(Screen::Browse);
    app.toast = Some(("saved".to_string(), 0));
    for width in [60, 80, 120] {
        let frame = frame_text(&app, width, 24, false);
        assert!(
            frame.contains("saved") || frame.contains("av"),
            "toast missing at width {width}\n{frame}"
        );
    }
}

/// A long token has to be broken on rendered-cluster boundaries: cutting
/// between the base of `❤️` and its variation selector, or inside a ZWJ
/// family, draws columns the code points do not predict and overflows the
/// row the wrapped line is placed in.
#[test]
fn wrap_breaks_long_tokens_between_clusters() {
    let token = "❤️👨‍👩🇫🇷中文abc";
    for width in 1..=12 {
        for line in wrap(token, width) {
            assert!(
                display_width(&line) <= width.max(2),
                "wrap({token:?}, {width}) produced {line:?}"
            );
            // A line may end on a selector that finished its own cluster
            // (`❤️`), but never on a joiner - that cluster continues on
            // the next row - and never starts inside a cluster.
            let last = line.chars().last().unwrap_or(' ');
            assert!(
                last != '\u{200d}',
                "wrap({token:?}, {width}) split a join: {line:?}"
            );
            let first = line.chars().next().unwrap_or(' ');
            assert!(
                first != '\u{200d}' && first != '\u{fe0f}' && first != '\u{fe0e}',
                "wrap({token:?}, {width}) started a row inside a cluster: {line:?}"
            );
        }
        let joined: String = wrap(token, width).concat();
        assert_eq!(
            joined.replace(' ', ""),
            token,
            "wrap({token:?}, {width}) lost or duplicated characters"
        );
    }
}

#[test]
fn wrap_preserves_indentation() {
    let lines = wrap("  fn main() {\n    run();\n  }", 40);
    assert_eq!(lines, vec!["  fn main() {", "    run();", "  }"]);
}

#[test]
fn list_rows_show_the_status_word() {
    let mut app = filter_app(vec![
        worker_named("able", "running"),
        worker_named("baker", "error"),
    ]);
    app.selected = 0;
    let frame = frame_text(&app, 100, 30, false);
    let plain = strip_escapes(&frame);
    assert!(
        plain.contains("able running"),
        "running should be spelled out"
    );
    assert!(plain.contains("baker error"), "error should be spelled out");
}

#[test]
fn a_result_summary_cannot_inject_escape_sequences() {
    // The selected row's sub-line is the one place external result text is
    // drawn. It goes through `push_data`, the same sanitising path as the
    // task line, so a hostile summary or artifact must not survive.
    let mut app = app_with(Screen::Browse);
    app.workers.push(crate::registry::Worker {
        incarnation: "".into(),
        name: "evil".into(),
        harness: "omp".into(),
        task: "x".into(),
        dir: std::path::PathBuf::from("/tmp").into(),
        session: "mx-evil".into(),
        created: 0,
        updated: 0,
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
    app.results = [result_of(
        "evil",
        false,
        "SUMMARYMARK x\x1b[2Jy\u{9b}2J http\x3a//x\x07\ttab\nline",
        "/tmp/ARTMARK\x1b]8;;http\x3a//x\x07",
    )]
    .into_iter()
    .collect();
    let frame = frame_text(&app, 100, 30, false);
    assert!(!frame.contains("\x1b[2J"), "CSI injection survived");
    assert!(!frame.contains("\u{9b}"), "C1 CSI injection survived");
    assert!(!frame.contains('\x07'), "BEL survived");
    assert!(!frame.contains('\n'), "a newline survived into the frame");
    assert!(!frame.contains("\x1b]"), "OSC introducer survived");
    assert!(!frame.contains("\u{9b}]"), "C1 OSC introducer survived");
    // The row is drawn, and only its sanitised text: the summary and the
    // artifact pointer are visible with their control bytes removed.
    let plain = strip_escapes(&frame);
    assert!(plain.contains("SUMMARYMARK"), "summary missing: {plain:?}");
    assert!(plain.contains("ARTMARK"), "artifact missing: {plain:?}");
    assert!(!plain.contains('\u{9b}'), "C1 survived");
    assert!(!plain.contains('\x07'), "BEL survived");
}

#[test]
fn no_color_keeps_everything_but_the_palette() {
    let mut app = filter_app(vec![worker_named("able", "running")]);
    app.screen = Screen::New(NewAgentForm::new(&Config::default()));
    let painted = frame_text(&app, 100, 30, false);
    let mut plain = painted.clone();
    Palette::Plain.apply(&mut plain);
    assert!(painted.contains("8;5;") && !plain.contains("8;5;"));
    assert!(plain.contains(BOLD) && plain.contains("\x1b[7m"));
    assert_eq!(strip_escapes(&plain), strip_escapes(&painted));
}

#[test]
fn the_palette_follows_no_color_then_the_config_then_the_terminal() {
    use crate::config::Theme::{Auto, Dark, Light};
    for (theme, no_color, terminal, want) in [
        (Auto, false, None, Palette::Dark),
        (Auto, false, Some("0;15"), Palette::Light),
        (Auto, false, Some("0;default;7"), Palette::Light),
        (Auto, false, Some("15;0"), Palette::Dark),
        (Auto, false, Some("0;default"), Palette::Dark),
        (Auto, false, Some(""), Palette::Dark),
        (Dark, false, Some("0;15"), Palette::Dark),
        (Light, false, Some("15;0"), Palette::Light),
        (Light, true, Some("0;15"), Palette::Plain),
    ] {
        let got = Palette::choose(theme, no_color, terminal);
        assert_eq!(got, want, "{theme:?} {no_color} {terminal:?}");
    }
}

/// WCAG relative luminance of a `38;5;N` or `48;5;N` sequence, N from 16 up.
fn luminance(sequence: &str) -> f64 {
    let index = sequence.trim_end_matches('m').rsplit(';').next().unwrap();
    let n: u32 = index.parse().unwrap();
    let rgb = if n >= 232 {
        [8 + 10 * (n - 232); 3]
    } else {
        [(n - 16) / 36, (n - 16) / 6 % 6, (n - 16) % 6]
            .map(|c| if c == 0 { 0 } else { 55 + 40 * c })
    };
    luminance_of(rgb)
}

fn luminance_of(rgb: [u32; 3]) -> f64 {
    let [r, g, b] = rgb.map(|c| {
        let c = f64::from(c) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

#[test]
fn light_text_is_readable_on_every_light_ground() {
    // The terminal's own: white, and the cream of Solarized Light.
    let mut grounds = vec![1.0, luminance_of([0xfd, 0xf6, 0xe3])];
    let is_ground = |sequence: &str| sequence.starts_with("\x1b[48;");
    let toast = LIGHT.iter().find(|(dark, _)| *dark == BG_TOAST).unwrap().1;
    for (dark, light) in LIGHT {
        assert_eq!(is_ground(dark), is_ground(light));
        if is_ground(light) && light != toast {
            grounds.push(luminance(light));
        }
    }
    let contrast = |ground: f64, text: &str| (ground + 0.05) / (luminance(text) + 0.05);
    for (dark, light) in LIGHT {
        if is_ground(dark) {
            continue;
        }
        let least = if dark == FAINT { 3.0 } else { 4.5 };
        for ground in &grounds {
            let got = contrast(*ground, light);
            assert!(got >= least, "{light:?} on {ground:.3}: {got:.2}");
        }
        if dark == FG {
            assert!(contrast(luminance(toast), light) >= 4.5);
        }
    }
}

#[test]
fn the_light_palette_leaves_no_dark_colour_behind() {
    let mut app = filter_app(vec![worker_named("able", "running")]);
    app.toast = Some(("saved".to_string(), 0));
    for screen in [
        Screen::Browse,
        Screen::New(NewAgentForm::new(&Config::default())),
        Screen::ConfirmKill("able".into()),
        Screen::Help { scroll: 0 },
        Screen::Log,
    ] {
        app.screen = screen;
        let painted = frame_text(&app, 100, 30, false);
        let mut light = painted.clone();
        Palette::Light.apply(&mut light);
        assert_eq!(strip_escapes(&light), strip_escapes(&painted));
        for part in light.split("\x1b[").skip(1) {
            if part.starts_with("38;5;") || part.starts_with("48;5;") {
                let end = part.find('m').unwrap();
                let colour = format!("\x1b[{}", &part[..=end]);
                assert!(
                    LIGHT.iter().any(|(_, light)| *light == colour),
                    "{colour:?}"
                );
            }
        }
    }
}
