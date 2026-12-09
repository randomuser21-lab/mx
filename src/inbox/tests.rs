use std::fmt::Write as _;
use super::base64::base64_encode;
use super::cursor::{
    load_cursor, save_cursor, save_cursor_after_generation_reset, MAX_CURSOR_FILE_BYTES,
};
use super::read::CHANNEL_READ_CAP;
use super::*;
use crate::registry::Worker;
use crate::worker::Health;
use std::fs;
use std::path::Path;

fn project(tag: &str) -> crate::util::TempRoot {
    let root = crate::util::TempRoot::new(&format!("inbox-{tag}"));
    fs::create_dir_all(root.join(".mx/workers")).unwrap();
    root
}
fn worker(root: &Path, name: &str) -> Worker {
    Worker {
        name: name.into(),
        harness: "claude".into(),
        task: "".into(),
        dir: root.into(),
        session: format!("mx-{name}").into(),
        created: 1,
        updated: 1,
        status: "running".into(),
        orchestrator: "".into(),
        parent: "".into(),
        depth: 0,
        socket: "".into(),
        mx_tools: None,
        model: "".into(),
        objective: "".into(),
        health: Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    }
}
fn append(worker: &Worker, text: &str) {
    use std::io::Write;
    let path = outbox_path(worker);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
}
fn read_now(root: &Path, worker: &Worker) -> Outcome {
    read(
        root,
        worker,
        &Options {
            since: None,
            reset: false,
            persist: true,
        },
    )
    .unwrap()
}
#[test]
fn complete_lines_advance_the_cursor_and_partial_lines_wait() {
    let root = project("partial");
    let w = worker(&root, "w");
    append(&w, "{\"a\":1}\n{\"b\":2}");
    let first = read_now(&root, &w);
    assert_eq!(first.lines.len(), 1);
    assert_eq!(first.lines[0].number, 1);
    assert_eq!(first.lines[0].json_text().as_deref(), Some("{\"a\":1}"));
    assert_eq!(first.skipped, 0);
    // The partial line is only returned once its newline arrived.
    append(&w, "\n");
    let second = read_now(&root, &w);
    assert_eq!(second.lines.len(), 1);
    assert_eq!(second.lines[0].number, 2);
    assert_eq!(second.lines[0].text, "{\"b\":2}");
    let third = read_now(&root, &w);
    assert!(third.lines.is_empty());
    assert_eq!(third.cursor, second.cursor);
}
#[test]
fn malformed_lines_are_returned_and_counted() {
    let root = project("malformed");
    let w = worker(&root, "w");
    append(&w, "not json\n{\"ok\":true}\n");
    let outcome = read_now(&root, &w);
    assert_eq!(outcome.lines.len(), 2);
    assert_eq!(outcome.skipped, 1);
    assert!(outcome.lines[0].parsed.is_none());
    assert_eq!(outcome.lines[0].to_json(), "{\"line\":1,\"json\":null}");
    assert_eq!(
        outcome.lines[1].to_json(),
        "{\"line\":2,\"json\":{\"ok\":true}}"
    );
}
/// foreign line that is not in the compact form is still normalized, so the
/// raw-slice fast path in `render_json` cannot change the JSON bytes.
#[test]
fn a_line_is_rendered_from_its_own_bytes_but_still_normalized() {
    let root = project("render");
    let w = worker(&root, "w");
    // Compact, as `submit-result` writes it: echoed verbatim.
    append(&w, "{\"kind\":\"note\"}\n");
    // Foreign spacing: parsed, then re-serialized compactly.
    append(&w, "{ \"a\" : 1 }\n");
    let outcome = read_now(&root, &w);
    assert_eq!(
        outcome.lines[0].to_json(),
        "{\"line\":1,\"json\":{\"kind\":\"note\"}}"
    );
    assert_eq!(
        outcome.lines[1].to_json(),
        "{\"line\":2,\"json\":{\"a\":1}}"
    );
    // The text keeps the line as written, which is what the human path shows.
    assert_eq!(outcome.lines[1].text, "{ \"a\" : 1 }");
}

#[test]
fn truncation_resets_the_cursor_with_a_warning() {
    let root = project("trunc");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
    assert_eq!(read_now(&root, &w).lines.len(), 3);
    // Truncate and write a fresh line: the stored offset is now past EOF.
    fs::write(outbox_path(&w), "{\"fresh\":true}\n").unwrap();
    let second = read_now(&root, &w);
    assert_eq!(second.lines.len(), 1);
    assert_eq!(second.lines[0].number, 1);
    assert_eq!(
        second.lines[0].json_text().as_deref(),
        Some("{\"fresh\":true}")
    );
    assert!(
        second
            .warnings
            .iter()
            .any(|w| w.contains("truncated, cursor reset")),
        "{:?}",
        second.warnings
    );
    // The reset must reach the persisted cursor (prime over the monotone
    // guard): a second read after the truncation delivers nothing instead
    // of replaying the fresh line forever.
    let third = read_now(&root, &w);
    assert!(third.lines.is_empty(), "{:?}", third.lines);
    assert!(
        !third
            .warnings
            .iter()
            .any(|w| w.contains("truncated, cursor reset")),
        "{:?}",
        third.warnings
    );
    let (persisted, warning) = load_cursor(&cursor_path(&root, "w"), "inbox");
    assert!(warning.is_none(), "{warning:?}");
    assert_eq!(Some(persisted.encode()), second.cursor);
}

#[test]
fn rotation_resets_the_cursor_and_the_next_read_is_empty() {
    let root = project("rotate");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
    assert_eq!(read_now(&root, &w).lines.len(), 3);
    // Rotation renames the consumed file aside (`<path>.1`); the next
    // append creates a fresh, shorter channel below the stored offset.
    rotate_past(&outbox_path(&w), 1);
    assert!(!outbox_path(&w).exists());
    append(&w, "{\"fresh\":true}\n");
    let second = read_now(&root, &w);
    assert_eq!(second.lines.len(), 1);
    assert_eq!(second.lines[0].number, 1);
    assert_eq!(
        second.lines[0].json_text().as_deref(),
        Some("{\"fresh\":true}")
    );
    assert!(
        second
            .warnings
            .iter()
            .any(|w| w.contains("truncated, cursor reset")),
        "{:?}",
        second.warnings
    );
    // No duplicate replay from the rotated generation.
    let third = read_now(&root, &w);
    assert!(third.lines.is_empty(), "{:?}", third.lines);
    assert!(
        !third
            .warnings
            .iter()
            .any(|w| w.contains("truncated, cursor reset")),
        "{:?}",
        third.warnings
    );
}

#[test]
fn a_missing_outbox_is_not_an_error() {
    let root = project("absent");
    let w = worker(&root, "w");
    let outcome = read_now(&root, &w);
    assert!(!outcome.present);
    assert_eq!(outcome.cursor, None);
    assert!(outcome.lines.is_empty());
    assert!(outcome.warnings.is_empty());
    // Nothing is written for a worker that has no outbox yet.
    assert!(!cursor_path(&root, "w").exists());
}

#[test]
fn since_reads_from_a_given_cursor_without_persisting_it() {
    let root = project("since");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n");
    let first = read_now(&root, &w);
    let saved = first.cursor.unwrap();
    append(&w, "{\"n\":2}\n{\"n\":3}\n");
    // A targeted re-read from zero is non-destructive.
    let replay = read(
        &root,
        &w,
        &Options {
            since: Some(Cursor::default()),
            reset: false,
            persist: false,
        },
    )
    .unwrap();
    assert_eq!(replay.lines.len(), 3);
    // The stored cursor still points after line 1, not after the replay.
    let after = read_now(&root, &w);
    assert_eq!(after.lines.len(), 2);
    assert_eq!(after.lines[0].number, 2);
    assert_eq!(Cursor::decode(&saved).unwrap().byte_offset, 8);
}

#[test]
fn reset_replays_the_whole_file() {
    let root = project("reset");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n{\"n\":2}\n");
    assert_eq!(read_now(&root, &w).lines.len(), 2);
    assert!(read_now(&root, &w).lines.is_empty());
    let replay = read(
        &root,
        &w,
        &Options {
            since: None,
            reset: true,
            persist: true,
        },
    )
    .unwrap();
    assert_eq!(replay.lines.len(), 2);
    assert!(read_now(&root, &w).lines.is_empty());
}

#[test]
fn an_oversized_line_is_skipped_not_wedged() {
    let root = project("oversized");
    let w = worker(&root, "w");
    let mut big = String::from("{\"n\":0,\"blob\":\"");
    big.push_str(&"x".repeat(CHANNEL_READ_CAP as usize));
    big.push_str("\"}\n");
    append(&w, &big);
    append(&w, "{\"n\":1}\n");
    let outcome = read_now(&root, &w);
    assert_eq!(outcome.lines.len(), 1, "{:?}", outcome.warnings);
    assert_eq!(outcome.lines[0].text, "{\"n\":1}");
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("skipped a line longer")),
        "{:?}",
        outcome.warnings
    );
    // The cursor moved past the oversized line: a second read has nothing.
    assert!(read_now(&root, &w).lines.is_empty());
}

#[test]
fn an_incomplete_line_below_the_cap_waits_for_a_newline() {
    let root = project("incomplete");
    let w = worker(&root, "w");
    // Longer than half the cap (so the read does not break early) but below
    // the cap and with no newline: a write in progress, not an oversized
    // line. The warning must say so.
    let partial = "x".repeat(CHANNEL_READ_CAP as usize / 2 + 1);
    append(&w, &partial);
    let outcome = read_now(&root, &w);
    assert!(outcome.lines.is_empty(), "{:?}", outcome.warnings);
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("incomplete line, waiting for newline")),
        "{:?}",
        outcome.warnings
    );
}

#[test]
fn has_outbox_ignores_a_dangling_symlink() {
    use std::os::unix::fs::symlink;
    let root = project("symlink");
    let w = worker(&root, "w");
    let path = outbox_path(&w);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // A worker that planted a dangling symlink: `is_file` would follow it
    // and report true, but read/append refuse it. has_outbox must agree.
    symlink("/nonexistent/target", &path).unwrap();
    assert!(!has_outbox(&w));
}

#[test]
fn a_cursor_inside_a_line_restarts_from_zero() {
    let root = project("midline");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n{\"n\":2}\n");
    // Offset 2 lands inside the first record: a hand-edited or foreign
    // cursor. Reading from there would fabricate a partial line.
    let outcome = read(
        &root,
        &w,
        &Options {
            since: Some(Cursor {
                byte_offset: 2,
                last_line: 1,
            }),
            reset: false,
            persist: false,
        },
    )
    .unwrap();
    assert_eq!(outcome.lines.len(), 2);
    assert_eq!(outcome.lines[0].number, 1);
    assert!(
        outcome.warnings.iter().any(|w| w.contains("line boundary")),
        "{:?}",
        outcome.warnings
    );
}

#[test]
fn a_read_only_state_directory_reads_without_persisting() {
    use std::os::unix::fs::PermissionsExt;
    let root = project("ro-state");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n");
    let state = root.join(".mx");
    // The read-only shape: the lock cannot be created, but the channel is
    // readable. The read must still return the lines.
    fs::set_permissions(&state, fs::Permissions::from_mode(0o555)).unwrap();
    let outcome = read_now(&root, &w);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(outcome.lines.len(), 1);
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("cursor not saved")),
        "{:?}",
        outcome.warnings
    );
    assert!(!cursor_path(&root, "w").exists());
}

#[test]
fn a_corrupt_cursor_file_starts_over_with_a_warning() {
    let root = project("corrupt");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n{\"n\":2}\n");
    fs::write(cursor_path(&root, "w"), "not json").unwrap();
    let outcome = read_now(&root, &w);
    assert_eq!(outcome.lines.len(), 2);
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("unreadable inbox cursor")),
        "{:?}",
        outcome.warnings
    );
}

#[test]
fn an_oversized_cursor_file_falls_back_cleanly() {
    let root = project("cursor-cap");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n{\"n\":2}\n");
    let cursor_file = cursor_path(&root, "w");
    fs::write(
        &cursor_file,
        "x".repeat(MAX_CURSOR_FILE_BYTES as usize + 1),
    )
    .unwrap();
    // Direct load: default cursor plus a warning, without parsing the
    // huge text into memory.
    let (cursor, warning) = load_cursor(&cursor_file, "inbox");
    assert_eq!(cursor, Cursor::default());
    let warning = warning.expect("an oversized cursor must warn");
    assert!(warning.contains("too large"), "{warning}");
    assert!(warning.contains("reading from the start"), "{warning}");
    // A consuming read degrades the same way: it delivers from the start
    // and rewrites a bounded cursor the next read finds clean.
    let outcome = read_now(&root, &w);
    assert_eq!(outcome.lines.len(), 2);
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("too large")),
        "{:?}",
        outcome.warnings
    );
    assert!(read_now(&root, &w).lines.is_empty());
    let (persisted, warning) = load_cursor(&cursor_file, "inbox");
    assert!(warning.is_none(), "{warning:?}");
    assert_eq!(
        persisted,
        Cursor {
            byte_offset: 16,
            last_line: 2
        }
    );
}

#[test]
fn a_symlinked_cursor_file_is_refused() {
    let root = project("cursor-symlink");
    let cursor_file = cursor_path(&root, "w");
    let target = root.join("elsewhere.cursor");
    // A perfectly valid cursor behind a symlink: following it would
    // parse, so the refusal proves the regular-file check runs first.
    fs::write(
        &target,
        "{\n  \"byte_offset\": 8,\n  \"last_line\": 1\n}\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&target, &cursor_file).unwrap();
    let (cursor, warning) = load_cursor(&cursor_file, "inbox");
    assert_eq!(cursor, Cursor::default());
    let warning = warning.expect("a symlinked cursor must warn");
    assert!(warning.contains("not a regular file"), "{warning}");
    assert!(warning.contains("reading from the start"), "{warning}");
}

#[test]
fn cursor_encodes_as_opaque_base64() {
    let cursor = Cursor {
        byte_offset: 4231,
        last_line: 17,
    };
    assert_eq!(cursor.encode(), "eyJvZmZzZXQiOjQyMzEsImxpbmUiOjE3fQ==");
    assert_eq!(
        Cursor::decode("eyJvZmZzZXQiOjQyMzEsImxpbmUiOjE3fQ==").unwrap(),
        cursor
    );
    assert!(Cursor::decode("not base64!").is_err());
    assert!(Cursor::decode(&base64_encode(b"{\"nope\":1}")).is_err());
    assert!(Cursor::decode("").is_err());
}

/// Sequential (serialised) reads do not double-deliver: the first read
/// saves its advanced cursor before returning, so a second read that loads
/// after that save sees nothing new. This pins only the sequential half of
/// the delivery contract (see the module comment in `read.rs`): it is NOT
/// an exactly-once guarantee for concurrent consumers. The scan runs
/// lock-free and only the cursor load/save are serialized, so two genuinely
/// concurrent reads can both load the same cursor and both deliver the
/// same lines (the documented at-least-once duplicate window), and the
/// save-before-return window means a caller killed between the save and
/// acting on the outcome loses those lines unseen. This test serialises
/// the reads precisely so the sequential assertion stays deterministic.
#[test]
fn sequential_reads_do_not_double_deliver() {
    let root = project("race");
    let w = worker(&root, "w");
    let mut expected = String::new();
    for n in 0..40 {
        let _ = writeln!(expected, "{{\"n\":{n}}}");
    }
    append(&w, &expected);
    let first = read_now(&root, &w).lines.len();
    let second = read_now(&root, &w).lines.len();
    assert_eq!(first, 40, "the first sequential read delivers every line");
    assert_eq!(
        second, 0,
        "a sequential read after the cursor save must not replay"
    );
    assert!(read_now(&root, &w).lines.is_empty());
}

/// The other half of the contract: reads that do not persist a cursor
/// between them both deliver the same lines. Two concurrent consuming
/// readers sit in exactly this shape for the duration of their lock-free
/// scans - neither has saved yet - so duplicate delivery is possible by
/// design and consumers must tolerate it (at-least-once, not exactly-once).
#[test]
fn reads_without_a_persisted_cursor_between_them_both_deliver() {
    let root = project("dup-window");
    let w = worker(&root, "w");
    append(&w, "{\"n\":1}\n{\"n\":2}\n");
    let peek = Options {
        since: None,
        reset: false,
        persist: false,
    };
    let first = read(&root, &w, &peek).unwrap();
    let second = read(&root, &w, &peek).unwrap();
    assert_eq!(first.lines.len(), 2);
    assert_eq!(second.lines.len(), 2, "the same lines are delivered twice");
    assert_eq!(
        first.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>(),
        second.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>()
    );
    // A peek never moved the stored cursor, so a consuming read still
    // delivers the lines once, and only then is the cursor advanced.
    assert_eq!(read_now(&root, &w).lines.len(), 2);
    assert!(read_now(&root, &w).lines.is_empty());
}

/// smaller cursor and finishes after a faster one must not rewind it.
#[test]
fn save_cursor_never_moves_backward() {
    let root = project("monotone");
    let cursor_file = cursor_path(&root, "w");
    // A fast reader already advanced the cursor to offset 100 / line 10.
    save_cursor(
        &root,
        &cursor_file,
        Cursor {
            byte_offset: 100,
            last_line: 10,
        },
    )
    .unwrap();
    // A slow reader that loaded an older position finishes late and tries to
    // save a smaller cursor: the persisted offset must not rewind.
    save_cursor(
        &root,
        &cursor_file,
        Cursor {
            byte_offset: 40,
            last_line: 4,
        },
    )
    .unwrap();
    let (saved, warning) = load_cursor(&cursor_file, "inbox");
    assert!(warning.is_none(), "{warning:?}");
    assert_eq!(
        saved,
        Cursor {
            byte_offset: 100,
            last_line: 10
        }
    );
    // A genuine advance still moves the cursor forward.
    save_cursor(
        &root,
        &cursor_file,
        Cursor {
            byte_offset: 200,
            last_line: 20,
        },
    )
    .unwrap();
    let (saved, _) = load_cursor(&cursor_file, "inbox");
    assert_eq!(
        saved,
        Cursor {
            byte_offset: 200,
            last_line: 20
        }
    );
}

/// A generation reset primes over the monotone guard, and the guard
/// still applies within the new generation afterwards.
#[test]
fn save_cursor_after_generation_reset_primes_over_the_monotone_guard() {
    let root = project("generation-reset");
    let cursor_file = cursor_path(&root, "w");
    save_cursor(
        &root,
        &cursor_file,
        Cursor {
            byte_offset: 100,
            last_line: 10,
        },
    )
    .unwrap();
    // The channel was truncated/rotated to a 15-byte fresh file: the
    // 100-byte phantom offset must not survive this save.
    save_cursor_after_generation_reset(
        &root,
        &cursor_file,
        Cursor {
            byte_offset: 15,
            last_line: 1,
        },
    )
    .unwrap();
    let (saved, warning) = load_cursor(&cursor_file, "inbox");
    assert!(warning.is_none(), "{warning:?}");
    assert_eq!(
        saved,
        Cursor {
            byte_offset: 15,
            last_line: 1
        }
    );
    // Within the new generation the monotone guard resumes: a slow
    // reader finishing late cannot rewind it.
    save_cursor(
        &root,
        &cursor_file,
        Cursor {
            byte_offset: 8,
            last_line: 1,
        },
    )
    .unwrap();
    let (saved, _) = load_cursor(&cursor_file, "inbox");
    assert_eq!(
        saved,
        Cursor {
            byte_offset: 15,
            last_line: 1
        }
    );
}

#[test]
fn an_outbox_path_cannot_leave_the_sandbox_directory() {
    let root = Path::new("/proj");
    for name in ["../../tmp/evil", "..", "a/b"] {
        let path = outbox_path(&worker(root, name));
        assert!(
            path.starts_with("/proj/sandbox/"),
            "`{name}` climbed out: {}",
            path.display()
        );
        assert_eq!(path.file_name().unwrap(), "OUTBOX.jsonl");
    }
    assert_eq!(
        outbox_path(&worker(root, "alpha")),
        Path::new("/proj/sandbox/alpha/OUTBOX.jsonl")
    );
}

#[test]
fn a_symlinked_outbox_is_refused() {
    let root = project("symlink");
    let w = worker(&root, "alpha");
    let path = outbox_path(&w);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let secret = root.join("secret");
    fs::write(&secret, "{\"kind\":\"note\",\"text\":\"host file\"}\n").unwrap();
    std::os::unix::fs::symlink(&secret, &path).unwrap();
    let err = read(
        &root,
        &w,
        &Options {
            since: None,
            reset: false,
            persist: false,
        },
    )
    .err()
    .expect("a symlink must not be read");
    assert!(err.contains("not a regular file"), "{err}");
}

#[test]
fn append_refuses_a_symlink() {
    let root = project("append-symlink");
    let target = root.join("target");
    fs::write(&target, "keep").unwrap();
    let link = root.join("OUTBOX.jsonl");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let err = append_line_path(&link, "{}").expect_err("a symlink must not be appended to");
    assert!(err.contains("not a regular file"), "{err}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
}

#[test]
fn append_refuses_a_symlinked_parent_directory() {
    let root = project("append-dirlink");
    let elsewhere = root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let sandbox = root.join("sandbox");
    fs::create_dir_all(&sandbox).unwrap();
    let child = sandbox.join("alpha");
    std::os::unix::fs::symlink(&elsewhere, &child).unwrap();
    let err = append_line_path(&child.join("OUTBOX.jsonl"), "{}")
        .expect_err("a symlinked directory must not be appended through");
    assert!(err.contains("symlinked directory"), "{err}");
    assert!(!elsewhere.join("OUTBOX.jsonl").exists());
}

#[test]
fn append_refuses_a_dangling_symlink_and_creates_nothing() {
    let root = project("append-dangling");
    let target = root.join("no-such-dir").join("target");
    let link = root.join("OUTBOX.jsonl");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    // A `create(true)` open would follow the dangling link and create the
    // target; `create_new`/`O_NOFOLLOW` must refuse and create nothing.
    let err = append_line_path(&link, "{}").expect_err("a dangling symlink must not be appended to");
    assert!(err.contains("not a regular file"), "{err}");
    assert!(!target.exists(), "the link target must not be created");
}

#[test]
fn append_creates_a_channel_then_appends_to_the_existing_file() {
    let root = project("append-create");
    let path = root.join("sub").join("OUTBOX.jsonl");
    // First append creates the parent and the file (`create_new` path);
    // second append reopens the existing regular file (`O_NOFOLLOW` path).
    append_line_path(&path, "{\"n\":1}").unwrap();
    append_line_path(&path, "{\"n\":2}").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "{\"n\":1}\n{\"n\":2}\n"
    );
}
