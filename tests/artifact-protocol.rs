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

/// Absent, not empty: no `--artifact` means no key at all, so an old line is
/// byte-identical to what it was before the field existed.
#[test]
fn submit_result_omits_artifact_when_none_is_given() {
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
    assert!(!line.contains("artifact"), "{line}");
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
    assert_eq!(out.matches("artifact").count(), 1, "{out}");
    assert!(out.contains(&line), "{out}");
    // The cursor contract: a second read is empty.
    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 0, "{out}");
}

/// The same read through the MCP tool: the extra key flows through the text
/// payload untouched, and a second call is still empty.
#[test]
fn an_artifact_line_is_visible_to_the_mcp_reader() {
    let p = Project::new("artifact-mcp");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "see the file",
        "--artifact",
        "notes.md",
    ]);
    assert!(ok, "{err}");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"read_worker\",\"arguments\":{\"name\":\"reporter\",\"inbox\":true}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("notes.md"), "{out}");
    assert!(out.contains("see the file"), "{out}");
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\\n\\n[]"), "second read must be empty: {out}");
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
