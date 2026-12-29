//! The `artifact` pointer on a result line: long prose goes to a file, the
//! channel carries a short structured record plus its path.
//!
//! The contract pinned here is the one in
//! `.mx/waves/loop2/comm-protocol.md` section 1: `artifact` is an array of
//! strings written last (after `at`), omitted entirely when no `--artifact` was
//! given, and a line without the key reads byte-identically to before.

mod common;

use common::*;
use std::fs;

/// `--artifact` is repeatable, order is preserved, and the key lands last so the
/// writer's bytes and a re-serialization stay identical.
#[test]
fn submit_result_writes_an_artifact_pointer() {
    let p = Project::new("artifact-pointer");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "see the file",
        "--artifact",
        ".mx/waves/loop2/x.md",
        "--artifact",
        "b.md",
    ]);
    assert!(ok, "{err}");
    let text = fs::read_to_string(p.dir.join("sandbox/reporter/OUTBOX.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    let line = text.trim_end();
    assert!(
        line.contains("\"artifact\":[\".mx/waves/loop2/x.md\",\"b.md\"]"),
        "{line}"
    );
    // Still one line, still one closing brace at the very end: the key is
    // appended inside the object, never after it.
    assert!(line.ends_with('}'), "{line}");
    // The key is last: nothing follows the artifact array but the brace.
    let at = line.find("\"at\":").unwrap();
    let artifact = line.find("\"artifact\":").unwrap();
    assert!(at < artifact, "{line}");
    assert_eq!(line.rfind(']'), Some(line.len() - 2), "{line}");
    // The short summary is still the human-visible part.
    assert!(line.contains("\"summary\":\"see the file\""), "{line}");
}

/// Every field is always written, even empty: no `--artifact` writes `[]`, so a
/// parent's read never becomes a presence check on a key.
#[test]
fn submit_result_writes_an_empty_artifact_list_when_none_is_given() {
    let p = Project::new("artifact-absent");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "plain report",
    ]);
    assert!(ok, "{err}");
    let text = fs::read_to_string(p.dir.join("sandbox/reporter/OUTBOX.jsonl")).unwrap();
    let line = text.trim_end();
    // Every field is always written, even empty: a key that disappears when it
    // is empty turns a parent's read into a presence check (`inbox/line.rs`).
    assert!(line.contains("\"artifact\":[]"), "{line}");
    assert!(line.ends_with('}'), "{line}");
}

/// A pointer past `MAX_ARTIFACT` is a prose body smuggled into the channel, so
/// it is refused rather than truncated, and nothing is written.
#[test]
fn submit_result_refuses_an_overlong_artifact() {
    let p = Project::new("artifact-toolong");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let long = "a".repeat(513);
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "x",
        "--artifact",
        &long,
    ]);
    assert!(!ok, "a 513-byte pointer must be refused");
    assert!(err.contains("longer than 512"), "{err}");
    let outbox = p.dir.join("sandbox/reporter/OUTBOX.jsonl");
    assert!(!outbox.exists(), "a refused submit writes nothing");
    // An empty path is a mistake, not a no-op.
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "x",
        "--artifact",
        "",
    ]);
    assert!(!ok);
    assert!(err.contains("--artifact needs a path"), "{err}");
}

/// The pointer survives the real read path: the JSON the parent gets is the
/// bytes the writer produced (the `render_json` raw-slice path), and the cursor
/// still consumes the line exactly once.
#[test]
fn an_artifact_line_round_trips_through_the_inbox() {
    let p = Project::new("artifact-roundtrip");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "see the file",
        "--artifact",
        ".mx/waves/loop2/x.md",
    ]);
    assert!(ok, "{err}");
    let line = fs::read_to_string(p.dir.join("sandbox/reporter/OUTBOX.jsonl"))
        .unwrap()
        .trim_end()
        .to_string();
    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    // The raw line is echoed verbatim, so the pointer appears exactly once and
    // the reader never had to re-serialize the object.
    assert_eq!(out.matches("\"artifact\":").count(), 1, "{out}");
    assert!(out.contains(&line), "{out}");
    // The cursor contract: a second read is empty.
    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 0, "{out}");
}

/// Backward compatibility on the READ side: a result line written by an older
/// mx has no `artifact` key at all, and the inbox must return it byte-for-byte
/// the same as any other line. The reader never requires the field, so an old
/// outbox line is neither rejected nor rewritten.
#[test]
fn an_old_result_line_without_an_artifact_reads_back_identically() {
    let p = Project::new("artifact-old-compat");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    // A pre-artifact result record: kind/ok/summary/at, but no `artifact` key.
    let old = r#"{"kind":"result","ok":true,"summary":"legacy report","at":1700000000}"#;
    outbox_append(&p, "reporter", &format!("{old}\n"));
    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    // Exactly one line comes back, and it is the original bytes verbatim.
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(
        out.contains(old),
        "the old line was not echoed verbatim: {out}"
    );
    assert!(out.contains("legacy report"), "{out}");
    // The absent field stays absent: the reader must not invent an artifact.
    assert!(
        !out.contains("artifact"),
        "an absent artifact was fabricated: {out}"
    );
}

/// `--files` carries paths, so it takes the same shape as `--artifact`:
/// comma-separated, repeatable, and `--files=a`. It used to overwrite instead of
/// accumulate, so `--files a --files b` silently kept only `b`.
#[test]
fn submit_result_files_accepts_every_path_spelling() {
    let p = Project::new("files-spellings");
    write_config(&p.dir);
    spawn_one(&p, "writer");
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "writer",
        "--summary",
        "touch three files",
        "--files",
        "a.rs,b.rs",
        "--files",
        "c.rs",
        "--files=d.rs",
    ]);
    assert!(ok, "{err}");
    let text = fs::read_to_string(p.dir.join("sandbox/writer/OUTBOX.jsonl")).unwrap();
    let line = text.trim_end();
    for expected in ["a.rs", "b.rs", "c.rs", "d.rs"] {
        assert!(line.contains(expected), "{expected} missing from {line}");
    }
}
