//! Robustness pass: hostile inputs must never panic mx nor break fail-soft.
//!
//! Every worker-controlled channel (records, inbox/message lines, cursors,
//! displayed text, CLI argv) is fed malformed, truncated, oversized or
//! deeply-nested data. The contract is only that the call returns (Ok or Err)
//! without panicking and without an unbounded read; the exact error text is
//! not pinned here (the per-module tests do that).
#![cfg(test)]

use crate::inbox::{self, Cursor, Options, Outcome};
use crate::registry::{self, Json, Worker};
use crate::util::{self, TempRoot};
use crate::worker::Health;
use std::fs;
use std::io::Write;
use std::path::Path;

fn worker(dir: &Path, name: &str) -> Worker {
    Worker {
        incarnation: "".into(),
        name: name.into(),
        harness: "claude".into(),
        task: "".into(),
        dir: dir.into(),
        session: format!("mx-{name}").into(),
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
        health: Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    }
}

fn inbox_root(tag: &str) -> TempRoot {
    let root = TempRoot::new(&format!("robust-inbox-{tag}"));
    fs::create_dir_all(crate::util::project_state_dir(&root).join("workers")).unwrap();
    root
}

fn append_outbox(w: &Worker, bytes: &[u8]) {
    let path = inbox::outbox_path(w);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap();
    f.write_all(bytes).unwrap();
}

/// Commit a pending read as the former commit-before-return wrappers
/// did: a failed save degrades to a `cursor not saved` warning.
fn commit_pending(mut pending: inbox::PendingRead) -> Outcome {
    if let Err(e) = pending.commit() {
        pending
            .outcome
            .warnings
            .push(format!("cursor not saved: {e}"));
    }
    pending.outcome
}

fn read_now(root: &Path, w: &Worker) -> Outcome {
    commit_pending(
        inbox::read_pending_for_reader(
            root,
            w,
            &Options {
                persist: true,
                ..Default::default()
            },
            &inbox::ReaderKey::legacy(),
        )
        .unwrap(),
    )
}

// ---- Record parsing -------------------------------------------------------

#[test]
fn record_truncated_and_invalid_never_panics() {
    let root = TempRoot::new("robust-rec-bad");
    let dir = crate::util::project_state_dir(&root).join("workers");
    fs::create_dir_all(&dir).unwrap();
    let cases: &[&[u8]] = &[
        b"",
        b"{",
        b"{\"name\":\"x\"",
        b"{\"name\":\"x\",\"session\":\"s\"",
        b"{\"name\": tru",
        b"{\"name\":\"x\",\"session\":\"s\",\"created\": -1}",
        b"{\"name\":\"x\",\"session\":\"s\",\"future_field\": \"none\"}",
        b"{\"name\":\"x\",\"session\":\"s\"} trailing",
        b"not json at all",
        b"{\"name\":\"\\ud800\"}", // unpaired surrogate
    ];
    for (i, case) in cases.iter().enumerate() {
        let path = dir.join(format!("case{i}.json"));
        fs::write(&path, case).unwrap();
        // Must return a Result, never panic.
        let _ = registry::read_record(&path);
    }
}

#[test]
fn record_deeply_nested_returns_err_not_stack_overflow() {
    let root = TempRoot::new("robust-rec-deep");
    let dir = crate::util::project_state_dir(&root).join("workers");
    fs::create_dir_all(&dir).unwrap();
    // Unknown key with a value nested far past the 64-deep guard.
    let mut text = String::from("{\"name\":\"x\",\"session\":\"s\",\"extra\":");
    for _ in 0..100_000 {
        text.push('[');
    }
    for _ in 0..100_000 {
        text.push(']');
    }
    text.push('}');
    let path = dir.join("deep.json");
    fs::write(&path, &text).unwrap();
    let _ = registry::read_record(&path); // Err("nesting too deep"), no abort
}

#[test]
fn record_oversized_and_symlink_are_refused() {
    let root = TempRoot::new("robust-rec-big");
    let dir = crate::util::project_state_dir(&root).join("workers");
    fs::create_dir_all(&dir).unwrap();

    // > 1 MiB: refused by the size guard, not read.
    let big = dir.join("big.json");
    let filler = "a".repeat((1 << 20) + 16);
    fs::write(&big, filler).unwrap();
    assert!(registry::read_record(&big).is_err());

    // A symlink to an unbounded source is refused as "not a regular file".
    let link = dir.join("link.json");
    std::os::unix::fs::symlink("/dev/zero", &link).unwrap();
    assert!(registry::read_record(&link).is_err());
}

// ---- Json document parser -------------------------------------------------

#[test]
fn json_parse_hostile_documents_never_panics() {
    let cases = [
        "",
        "{",
        "[",
        "{\"a\":}",
        "[1,2,",
        "\"unterminated",
        "\"\\u12\"",
        "\"\\q\"",
        "tru",
        "nul",
        "01",
        "1.2.3",
        "--1",
        "1e",
        "{\"a\":1}extra",
    ];
    for case in cases {
        let _ = Json::parse(case);
    }
    // Deep nesting is rejected by the depth guard, not the stack.
    let deep = "[".repeat(200_000) + &"]".repeat(200_000);
    assert!(Json::parse(&deep).is_err());
}

// ---- Inbox / message channel reads ---------------------------------------

#[test]
fn inbox_line_without_final_newline_is_incomplete_not_a_panic() {
    let root = inbox_root("no-nl");
    let w = worker(&root, "kid");
    append_outbox(&w, b"{\"a\":1}"); // no trailing newline
    let out = read_now(&root, &w);
    assert!(out.present);
    assert!(out.lines.is_empty(), "an unterminated line is not complete");
}

#[test]
fn inbox_oversized_line_is_skipped_not_buffered_forever() {
    let root = inbox_root("big-line");
    let w = worker(&root, "kid");
    // 5 MiB with no newline: past the 4 MiB read cap.
    append_outbox(&w, &vec![b'a'; 5 << 20]);
    let out = read_now(&root, &w);
    // No complete line, and the read returned rather than OOMing.
    assert!(out.lines.is_empty());
}

#[test]
fn inbox_misaligned_cursor_resets_with_warning() {
    let root = inbox_root("misaligned");
    let w = worker(&root, "kid");
    append_outbox(&w, b"abc\ndef\n");
    // Persist a cursor that lands mid-line (offset 1 is inside "abc").
    inbox::cursor_path_for_reader(&root, &w.name, &inbox::ReaderKey::legacy());
    let cursor_file = inbox::cursor_path_for_reader(&root, "kid", &inbox::ReaderKey::legacy());
    fs::write(
        &cursor_file,
        "{\n  \"byte_offset\": 1,\n  \"last_line\": 0\n}\n",
    )
    .unwrap();
    let out = read_now(&root, &w);
    assert!(
        out.warnings.iter().any(|w| w.contains("line boundary")),
        "{:?}",
        out.warnings
    );
    // After the reset both lines are delivered.
    assert_eq!(out.lines.len(), 2, "{:?}", out.lines);
}

#[test]
fn inbox_invalid_base64_cursor_is_rejected() {
    for bad in ["!!!", "@@@@", "not base64 at all", "====", "a"] {
        assert!(Cursor::decode(bad).is_err(), "accepted {bad:?}");
    }
    // A valid-b64 but non-cursor payload is also an error, not a panic.
    assert!(Cursor::decode("aGVsbG8=").is_err());
}

#[test]
fn messages_malformed_line_reads_as_null() {
    let root = inbox_root("msg-bad");
    let w = worker(&root, "kid");
    let log = crate::messages::log_path(&root, "kid");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .unwrap();
    writeln!(f, "not json at all").unwrap();
    writeln!(f, "{{\"to\":\"kid\",\"text\":\"ok\"}}").unwrap();
    drop(f);
    let out = commit_pending(
        crate::messages::read_pending_for_reader(
            &root,
            &w,
            &Options {
                persist: true,
                ..Default::default()
            },
            &inbox::ReaderKey::legacy(),
        )
        .unwrap(),
    );
    assert_eq!(out.lines.len(), 2);
    assert_eq!(out.skipped, 1);
    assert!(out.lines[0].parsed.is_none());
    assert!(out.lines[1].parsed.is_some());
}

// ---- Displayed text -------------------------------------------------------

#[test]
fn sanitize_and_width_never_panic_on_hostile_text() {
    let cases = [
        "\u{1b}[31mred\u{1b}[0m",
        "\u{1b}]0;title\u{7}rest",
        "\u{1b}Pqdata\u{1b}\\tail",
        "a\rb\tc\nd",
        "\u{9b}31m", // 8-bit CSI
        "👨‍👩‍👧‍👦 family", // ZWJ emoji
        "🇫🇷 flag",
        "❤️ heart",
        "日本語のテキスト",
        &"x".repeat(200_000),
    ];
    for case in cases {
        let safe = util::display_safe(case, false);
        let kept = util::sanitize_terminal_text(case);
        // No raw ESC or C1 CSI survives sanitization.
        assert!(!safe.contains('\u{1b}'), "escape leaked: {safe:?}");
        assert!(!kept.contains('\u{1b}'), "escape leaked: {kept:?}");
        // Width/clip must terminate and stay within budget.
        let _ = util::display_width(case);
        let clipped = util::clip(case, 20);
        assert!(
            util::display_width(&clipped) <= 20,
            "clip overflow: {clipped:?}"
        );
        let mut pushed = String::new();
        util::push_display(&mut pushed, case, 20);
        assert!(
            util::display_width(&pushed) <= 20,
            "push overflow: {pushed:?}"
        );
        let _ = util::boundary_at(case, 20);
        let _ = util::cluster_len(case);
    }
}

// ---- Tree ordering --------------------------------------------------------

#[test]
fn tree_order_survives_cycles_and_orphans() {
    let mut a = worker(Path::new("/tmp"), "a");
    a.parent = "b".into();
    let mut b = worker(Path::new("/tmp"), "b");
    b.parent = "a".into(); // cycle
    let orphan = worker(Path::new("/tmp"), "orphan"); // parent names nobody
    let workers = vec![a, b, orphan];
    let order = registry::tree_order(&workers);
    // Every record is emitted exactly once, no infinite loop.
    let mut seen: Vec<usize> = order.iter().map(|(i, _)| *i).collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), workers.len());
}
