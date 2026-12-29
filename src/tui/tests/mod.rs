//! Test helpers shared by the per-area test submodules. The behaviour under
//! test lives in the parent `tui` module and its submodules.

use super::*;

/// Compose a frame and paint it into one string, the way the dashboard
/// does. `full_clear` mirrors the screen clear the terminal issues itself.
fn frame_text(app: &App, width: usize, height: usize, full_clear: bool) -> String {
    let frame = compose(app, width, height);
    let mut out = String::new();
    if full_clear {
        out.push_str("\x1b[2J");
    }
    out.push_str("\x1b[?25l");
    paint(&frame, None, &mut out);
    out
}

fn app_with(screen: Screen) -> App {
    // Every built-in harness points at `echo` so the installed-harness picker
    // has a deterministic, machine-independent list in unit tests.
    let mut cfg = Config::default();
    for h in &mut cfg.harnesses {
        h.command = "echo".to_string();
    }
    App {
        root: std::path::PathBuf::from("/tmp/project"),
        cfg,
        workers: Vec::new(),
        selected: 0,
        screen,
        toast: None,
        orchestrator: String::new(),
        quit: false,
        size: (100, 30),
        filter: Field::new(""),
        filtering: false,
        log: Vec::new(),
        log_scroll: 0,
        feed: HashMap::new(),
        seen: HashMap::new(),
        results: HashMap::new(),
        input: None,
        tree: TreeIndex::default(),
        objective_count: 0,
    }
}

fn one_worker(app: &mut App) {
    app.workers.push(crate::registry::Worker {
        incarnation: "".into(),
        name: "w".into(),
        harness: "omp".into(),
        task: "build it".into(),
        dir: std::path::PathBuf::from("/tmp/project").into(),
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
}

/// Drop SGR/CSI sequences so a test can assert on what a human reads.
fn strip_escapes(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        for next in chars.by_ref() {
            if next.is_ascii_alphabetic() {
                break;
            }
        }
    }
    out
}

fn worker_named(name: &str, status: &str) -> crate::registry::Worker {
    crate::registry::Worker {
        incarnation: "".into(),
        name: name.into(),
        harness: "omp".into(),
        task: "tick".into(),
        dir: std::path::PathBuf::from(format!("/tmp/{name}")).into(),
        session: format!("mx-{name}").into(),
        created: 0,
        updated: 0,
        status: status.into(),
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
    }
}

fn filter_app(workers: Vec<crate::registry::Worker>) -> App {
    let mut app = app_with(Screen::Browse);
    app.workers = workers;
    app
}

fn log_app(lines: usize, size: (usize, usize)) -> App {
    let mut app = app_with(Screen::Log);
    app.size = size;
    app.log = (1..=lines)
        .map(|n| format!("2026-11-15T14:57:0{}Z warn cli line {}", n % 10, n))
        .collect();
    app
}

fn result_of(
    name: &str,
    ok: bool,
    summary: &str,
    artifact: &str,
) -> (String, crate::inbox::ResultHead) {
    (
        name.to_string(),
        crate::inbox::ResultHead {
            ok,
            summary: summary.into(),
            artifact: artifact.into(),
        },
    )
}

fn feed_of(name: &str, lines: u64) -> crate::feed::Feed {
    crate::feed::Feed {
        name: name.into(),
        lines,
        grew: false,
    }
}

/// A pane row that is short leaves the previous frame's tail on screen;
/// one that is long wraps, and the following row's cursor move then lands
/// on top of the wrapped remnant. Both read as graphical garbage, so every
/// composed row must be exactly the frame width.
fn assert_rows_exact(app: &App, label: &str, width: usize, height: usize) {
    let frame = compose(app, width, height);
    let mut bad = Vec::new();
    for row in 0..height {
        let plain = strip_escapes(frame.row(row));
        let got = display_width(&plain);
        if got != width {
            bad.push(format!("row {row} is {got}, want {width}: {plain:?}"));
        }
        // A control character counts zero columns but still acts on the
        // terminal: a tab jumps to the next 8-column stop and a `\r`
        // returns the cursor to column 0, both of which overflow or
        // overwrite the row after the width check has passed.
        if let Some(ch) = plain.chars().find(|c| c.is_control() && *c != '\n') {
            bad.push(format!(
                "row {row} holds control {:#x}: {plain:?}",
                ch as u32
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{label} at {width}x{height}: {}",
        bad.join("\n")
    );
}

mod feed;
mod filter;
mod keys;
mod keys_map;
mod layout;
mod log;
mod render;
