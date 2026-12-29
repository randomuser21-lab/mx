mod common;

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
/// The orchestrator reads each complete line exactly once: the first call
/// returns everything appended so far, the second returns nothing.
#[test]
fn inbox_reads_appends_once_and_persists_the_cursor() {
    let p = Project::new("inbox-once");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    outbox_append(&p, "reporter", "{\"kind\":\"note\",\"what\":\"a\"}\n");
    outbox_append(&p, "reporter", "{\"kind\":\"done\"}\n");
    outbox_append(&p, "reporter", "{\"kind\":\"note\",\"what\":\"b\"}\n");

    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 3, "{out}");
    assert!(out.contains("\"name\":\"reporter\""), "{out}");
    assert!(out.contains("\"skipped\":0"), "{out}");
    assert!(out.contains("\"json\":{\"kind\":\"done\"}"), "{out}");
    assert!(
        out.contains("\"cursor\":\""),
        "cursor must be encoded: {out}"
    );
    // The cursor file lives beside the worker records.
    let cursors: Vec<_> = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".inbox.cursor"))
        .collect();
    assert_eq!(cursors.len(), 1, "{cursors:?}");
    let saved = fs::read_to_string(cursors[0].path()).unwrap();
    assert!(saved.contains("\"byte_offset\""), "{saved}");
    assert!(saved.contains("\"last_line\": 3"), "{saved}");

    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert!(out.contains("\"skipped\":0"), "{out}");
}

/// A line without its newline is a write in progress: it stays invisible and
/// the cursor must not pass it.
#[test]
fn inbox_waits_for_the_newline_before_returning_a_line() {
    let p = Project::new("inbox-partial");
    write_config(&p.dir);
    spawn_one(&p, "writer");
    outbox_append(&p, "writer", "{\"a\":1}");
    let (ok, out, err) = p.run(&["worker", "inbox", "writer", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    outbox_append(&p, "writer", "\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "writer", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(out.contains("\"json\":{\"a\":1}"), "{out}");
}

/// A malformed line is never swallowed: it comes back with `json: null` and
/// bumps `skipped`, and the rest of the read still works.
#[test]
fn inbox_reports_malformed_json_instead_of_failing() {
    let p = Project::new("inbox-badjson");
    write_config(&p.dir);
    spawn_one(&p, "sloppy");
    outbox_append(&p, "sloppy", "not json\n{\"kind\":\"ok\"}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "sloppy", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"skipped\":1"), "{out}");
    assert!(out.contains("\"line\":1,\"json\":null"), "{out}");
    assert!(
        out.contains("\"line\":2,\"json\":{\"kind\":\"ok\"}"),
        "{out}"
    );
    // Human output names the problem instead of dropping the line. The read
    // above already committed the cursor, so one more malformed line is queued
    // for this pass: asserting on an empty read (as this did) proved nothing
    // about the human path at all.
    outbox_append(&p, "sloppy", "not json either\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "sloppy"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("invalid JSON: not json either"),
        "the human path must name the malformed line: {out}"
    );
}

/// A worker that never wrote anything is not an error; the JSON cursor is
/// null so a caller can tell "no outbox" from "nothing new".
#[test]
fn inbox_without_an_outbox_succeeds_with_a_null_cursor() {
    let p = Project::new("inbox-absent");
    write_config(&p.dir);
    spawn_one(&p, "quiet");
    let (ok, out, err) = p.run(&["worker", "inbox", "quiet", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"cursor\":null"), "{out}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert!(out.contains("\"skipped\":0"), "{out}");
    // Human output points at the path a worker is expected to write.
    let (ok, out, err) = p.run(&["worker", "inbox", "quiet"]);
    assert!(ok, "{err}");
    assert!(out.contains("no OUTBOX.jsonl yet"), "{out}");
    assert!(out.contains("sandbox/quiet/OUTBOX.jsonl"), "{out}");
}

/// An unknown worker name is a hard error, like every other worker command.
#[test]
fn inbox_rejects_an_unknown_worker() {
    let p = Project::new("inbox-unknown");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "inbox", "nobody"]);
    assert!(!ok);
    assert!(err.contains("unknown worker 'nobody'"), "{err}");
    let (ok, _, err) = p.run(&["worker", "inbox"]);
    assert!(!ok);
    assert!(err.contains("--all"), "{err}");
    // A name combined with --all must not be silently ignored.
    let (ok, _, err) = p.run(&["worker", "inbox", "nobody", "--all"]);
    assert!(!ok);
    assert!(err.contains("not both"), "{err}");
}

/// A replaced file (truncate then append) cannot use the stored offset: mx
/// restarts from zero and says so on stderr.
#[test]
fn inbox_resets_after_truncation_with_a_warning() {
    let p = Project::new("inbox-trunc");
    write_config(&p.dir);
    spawn_one(&p, "cycler");
    outbox_append(&p, "cycler", "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "cycler", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 3, "{out}");
    fs::write(
        p.dir.join("sandbox/cycler/OUTBOX.jsonl"),
        "{\"fresh\":true}\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "inbox", "cycler", "--json"]);
    assert!(ok, "{err}");
    assert!(err.contains("truncated, cursor reset"), "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(
        out.contains("\"line\":1,\"json\":{\"fresh\":true}"),
        "{out}"
    );
}

/// --reset replays the file from the beginning for exactly this call, then
/// stores the resulting position so the next read is silent again.
#[test]
fn inbox_reset_replays_everything() {
    let p = Project::new("inbox-reset");
    write_config(&p.dir);
    spawn_one(&p, "replayer");
    outbox_append(&p, "replayer", "{\"n\":1}\n{\"n\":2}\n");
    let (ok, _, err) = p.run(&["worker", "inbox", "replayer"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "inbox", "replayer", "--reset", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 2, "{out}");
    let (ok, out, err) = p.run(&["worker", "inbox", "replayer", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}

/// --since replays from an explicit cursor without touching the stored one.
#[test]
fn inbox_since_replays_without_moving_the_cursor() {
    let p = Project::new("inbox-since");
    write_config(&p.dir);
    spawn_one(&p, "sourced");
    outbox_append(&p, "sourced", "{\"n\":1}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "sourced", "--json"]);
    assert!(ok, "{err}");
    let cursor = out
        .split("\"cursor\":\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_string();
    outbox_append(&p, "sourced", "{\"n\":2}\n");
    // The zero cursor re-reads the first line as well.
    let zero = "eyJvZmZzZXQiOjAsImxpbmUiOjB9";
    let (ok, out, err) = p.run(&["worker", "inbox", "sourced", "--since", zero, "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 2, "{out}");
    // The stored cursor still points after line 1, and --since moved nothing.
    let saved: Vec<_> = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".inbox.cursor"))
        .collect();
    assert_eq!(saved.len(), 1);
    let text = fs::read_to_string(saved[0].path()).unwrap();
    assert!(text.contains("\"last_line\": 1"), "{text}");
    // Re-reading from the cursor the caller just received returns only line 2.
    let (ok, out, err) = p.run(&["worker", "inbox", "sourced", "--since", &cursor, "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(out.contains("\"line\":2"), "{out}");
    // The persisted position is unchanged by both replays.
    let text = fs::read_to_string(saved[0].path()).unwrap();
    assert!(text.contains("\"last_line\": 1"), "{text}");
    // A malformed cursor is rejected.
    let (ok, _, err) = p.run(&["worker", "inbox", "sourced", "--since", "nope"]);
    assert!(!ok);
    assert!(err.contains("base64") || err.contains("invalid"), "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "inbox",
        "sourced",
        "--since",
        "eyJvZmZzZXQiOjAsImxpbmUiOjB9",
        "--all",
    ]);
    assert!(!ok);
    assert!(err.contains("--all"), "{err}");
}

/// --all returns the workers that actually have an outbox, and skips the rest.
#[test]
fn inbox_all_lists_only_workers_with_an_outbox() {
    let p = Project::new("inbox-all");
    write_config(&p.dir);
    for name in ["alpha", "bravo", "charlie", "delta"] {
        spawn_one(&p, name);
    }
    outbox_append(&p, "alpha", "{\"who\":\"alpha\"}\n");
    outbox_append(&p, "bravo", "{\"who\":\"bravo\"}\n");
    outbox_append(&p, "charlie", "not json\n");
    // delta never wrote anything and must not appear.
    let (ok, out, err) = p.run(&["worker", "inbox", "--all", "--json"]);
    assert!(ok, "{err}");
    assert!(out.starts_with("{\"workers\":{"), "{out}");
    for name in ["alpha", "bravo", "charlie"] {
        assert!(out.contains(&format!("\"{name}\":{{")), "{name}: {out}");
    }
    assert!(!out.contains("delta"), "{out}");
    assert!(out.contains("\"skipped\":1"), "{out}");
    // A second pass is silent for every worker.
    let (ok, out, err) = p.run(&["worker", "inbox", "--all", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"lines\":[]").count(), 3, "{out}");
    // Human output prefixes every message with its worker.
    outbox_append(&p, "alpha", "{\"who\":\"alpha\"}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "--all"]);
    assert!(ok, "{err}");
    assert!(out.contains("alpha:2"), "{out}");
}

/// `list --json` announces which workers have an outbox, which is what a
/// script uses to decide whether to read one.
#[test]
fn list_json_reports_has_outbox() {
    let p = Project::new("inbox-list-flag");
    write_config(&p.dir);
    spawn_one(&p, "writer");
    spawn_one(&p, "silent");
    outbox_append(&p, "writer", "{\"a\":1}\n");
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let writer = json.split("\"name\":\"writer\"").nth(1).unwrap();
    assert!(writer.contains("\"has_outbox\":true"), "{json}");
    let silent = json.split("\"name\":\"silent\"").nth(1).unwrap();
    assert!(silent.contains("\"has_outbox\":false"), "{json}");
}

/// A killed worker keeps its record, so a late collection still works — the
/// scenario the cursor exists for.
#[test]
fn inbox_reads_a_killed_worker_and_forget_seeds_the_cursor_at_eof() {
    let p = Project::new("inbox-killed");
    write_config(&p.dir);
    spawn_one(&p, "gone");
    let (ok, _, err) = p.run(&["worker", "kill", "gone"]);
    assert!(ok, "{err}");
    outbox_append(&p, "gone", "{\"kind\":\"done\"}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "gone", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(state_dir(&p.dir).join("workers").exists());
    let cursors = |p: &Project| {
        fs::read_dir(state_dir(&p.dir).join("workers"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".inbox.cursor"))
            .count()
    };
    assert_eq!(cursors(&p), 1);
    let (ok, _, err) = p.run(&["worker", "kill", "gone", "--forget"]);
    assert!(ok, "{err}");
    // LC-07: the record is gone, the outbox file is kept untouched in the
    // user-visible sandbox, and the cursor is seeded at its EOF (one cursor
    // file remains) so a same-name successor cannot replay these lines.
    assert_eq!(cursors(&p), 1);
    assert!(p.dir.join("sandbox/gone/OUTBOX.jsonl").is_file());
    let (ok, _, err) = p.run(&["worker", "inbox", "gone"]);
    assert!(!ok);
    assert!(err.contains("unknown worker"), "{err}");
}

/// Inside a worker, `mx worker inbox` with no name reads its own outbox: the
/// name is already in `MX_AGENT/MX_WORKER`, and requiring it again was a papercut.
#[test]
fn inbox_without_a_name_defaults_to_the_callers_own_outbox() {
    let p = Project::new("inbox-self");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "kid", "--task", "y"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "kid"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "submit-result", "--summary", "all good"], &env);
    assert!(ok, "{err}");

    let (ok, out, err) = p.run_env(&["worker", "inbox"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("all good"), "{out}");

    // Without an identity there is still no default: the orchestrator must name
    // the worker it means.
    let (ok, _, err) = p.run(&["worker", "inbox"]);
    assert!(!ok);
    assert!(err.contains("needs a worker name"), "{err}");
}

/// A worker's channel reads stop at its own subtree. `kid` reads itself and
/// its grandchild but never its sibling `other`, and the refusal does not even
/// drain `other`'s outbox - the leak `p2-scope2` hit was a child listing every
/// worker in the project except itself and its ancestor.
#[test]
fn inbox_reads_are_scoped_to_the_callers_subtree() {
    let p = Project::new("inbox-scope");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "root", "--task", "x"]);
    assert!(ok, "{err}");
    // `spawn` takes the parent from the caller's identity (MX_AGENT): that is
    // how a real worker's child gets its parent. MX_PARENT is not an input.
    for (name, parent) in [("kid", "root"), ("other", "root"), ("grand", "kid")] {
        let (ok, _, err) = p.run_env(
            &["worker", "spawn", "--name", name, "--task", "x"],
            &[("MX_AGENT", parent)],
        );
        assert!(ok, "{err}");
    }
    for name in ["root", "kid", "other", "grand"] {
        outbox_append(&p, name, &format!("{{\"who\":\"{name}\"}}\n"));
    }
    let kid = [("MX_AGENT", "kid"), ("MX_PARENT", "root")];

    // (a) --all lists the caller and its own subtree only.
    let (ok, out, err) = p.run_env(&["worker", "inbox", "--all", "--json"], &kid);
    assert!(ok, "{err}");
    // (d) the envelope is unchanged: {"workers":{…}}.
    assert!(out.starts_with("{\"workers\":{"), "{out}");
    assert!(out.contains("\"kid\":{"), "{out}");
    assert!(out.contains("\"grand\":{"), "{out}");
    assert!(!out.contains("\"root\":{"), "{out}");
    assert!(!out.contains("\"other\":{"), "{out}");

    // (b) a sibling is refused by name, with the names that are in range.
    let (ok, out, err) = p.run_env(&["worker", "inbox", "other"], &kid);
    assert!(!ok, "a sibling's outbox must not be readable: {out}");
    assert!(err.contains("other"), "{err}");
    assert!(err.contains("kid"), "{err}");
    assert!(out.is_empty(), "{out}");

    // (c) the root still reads the whole project, including the outbox the
    // refused read above left untouched.
    let root = [("MX_AGENT", "root")];
    let (ok, out, err) = p.run_env(&["worker", "inbox", "--all", "--json"], &root);
    assert!(ok, "{err}");
    for name in ["root", "kid", "other", "grand"] {
        assert!(out.contains(&format!("\"{name}\":{{")), "{name}: {out}");
    }
    assert!(out.contains("\"who\":\"other\""), "{out}");

    // The orchestrator, with no identity at all, is unrestricted as before.
    let (ok, out, err) = p.run(&["worker", "inbox", "--all", "--json"]);
    assert!(ok, "{err}");
    for name in ["root", "kid", "other", "grand"] {
        assert!(out.contains(&format!("\"{name}\":{{")), "{name}: {out}");
    }

    // (e) a bare `mx worker inbox` from the child is its own outbox.
    outbox_append(&p, "kid", "{\"who\":\"kid-again\"}\n");
    let (ok, out, err) = p.run_env(&["worker", "inbox"], &kid);
    assert!(ok, "{err}");
    assert!(out.contains("kid-again"), "{out}");
    assert!(!out.contains("other"), "{out}");
}

/// `mx worker messages` stops at the caller's subtree: a child reading a
/// sibling's message log is a leak the CLI refuses.
#[test]
fn messages_reads_are_scoped_to_the_callers_subtree() {
    let p = Project::new("messages-scope");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "root", "--task", "x"]);
    assert!(ok, "{err}");
    for (name, parent) in [("kid", "root"), ("other", "root")] {
        let (ok, _, err) = p.run_env(
            &["worker", "spawn", "--name", name, "--task", "x"],
            &[("MX_AGENT", parent)],
        );
        assert!(ok, "{err}");
    }
    let root = [("MX_AGENT", "root")];
    let kid = [("MX_AGENT", "kid"), ("MX_PARENT", "root")];

    // A message for the sibling, and one for the child.
    for (to, text) in [("other", "root secret"), ("kid", "kid note")] {
        let (ok, _, err) = p.run(&["worker", "send", to, text]);
        assert!(ok, "{err}");
    }

    // A sibling's log is refused by name, with the names that are in range.
    let (ok, out, err) = p.run_env(&["worker", "messages", "other"], &kid);
    assert!(!ok, "a sibling's message log must not be readable: {out}");
    assert!(err.contains("other"), "{err}");
    assert!(err.contains("kid"), "{err}");

    // The refusal drained nothing: the root still reads the message.
    let (ok, out, err) = p.run_env(&["worker", "messages", "other", "--json"], &root);
    assert!(ok, "{err}");
    assert!(out.contains("root secret"), "{out}");

    // Bare `mx worker messages` from the child is its own log.
    let (ok, out, err) = p.run_env(&["worker", "messages"], &kid);
    assert!(ok, "{err}");
    assert!(out.contains("kid note"), "{out}");
    assert!(!out.contains("root secret"), "{out}");

    // Without an identity there is still no default, and the orchestrator's
    // --all still sees every log.
    let (ok, _, err) = p.run(&["worker", "messages"]);
    assert!(!ok);
    assert!(err.contains("needs a worker name"), "{err}");
    let (ok, out, err) = p.run(&["worker", "messages", "--all", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"other\":{"), "{out}");
    assert!(out.contains("\"kid\":{"), "{out}");
}
/// root -> kid -> grand: two distinct ancestors can both read `grand`.
fn spawn_reader_tree(p: &Project) {
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "root", "--task", "x"]);
    assert!(ok, "{err}");
    for (name, parent) in [("kid", "root"), ("grand", "kid")] {
        let (ok, _, err) = p.run_env(
            &["worker", "spawn", "--name", name, "--task", "x"],
            &[("MX_AGENT", parent)],
        );
        assert!(ok, "{err}");
    }
}

/// S4/T6: two parents reading the same worker advance independently. On the
/// old shared per-worker cursor the first reader consumed the line for
/// everyone, so the second parent got `lines: []` as if nothing was new.
/// Delivery is at-least-once per reader: each reader gets the line once
/// across its own committed reads, with no duplicate for that same reader.
#[test]
fn inbox_two_parents_read_the_same_worker_independently() {
    let p = Project::new("inbox-two-readers");
    write_config(&p.dir);
    spawn_reader_tree(&p);
    outbox_append(&p, "grand", "{\"who\":\"grand\",\"n\":1}\n");
    let root = [("MX_AGENT", "root")];
    let kid = [("MX_AGENT", "kid")];

    let (ok, out, err) = p.run_env(&["worker", "inbox", "grand", "--json"], &root);
    assert!(ok, "{err}");
    assert!(
        out.contains("\"json\":{\"who\":\"grand\",\"n\":1}"),
        "{out}"
    );
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");

    // The second parent still gets the report the first one committed.
    let (ok, out, err) = p.run_env(&["worker", "inbox", "grand", "--json"], &kid);
    assert!(ok, "{err}");
    assert!(
        out.contains("\"json\":{\"who\":\"grand\",\"n\":1}"),
        "{out}"
    );
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");

    // Neither reader is handed the same line twice after committing.
    for env in [&root, &kid] {
        let (ok, out, err) = p.run_env(&["worker", "inbox", "grand", "--json"], env);
        assert!(ok, "{err}");
        assert!(out.contains("\"lines\":[]"), "{out}");
    }

    // A later line reaches each reader once, independently.
    outbox_append(&p, "grand", "{\"who\":\"grand\",\"n\":2}\n");
    for env in [&root, &kid] {
        let (ok, out, err) = p.run_env(&["worker", "inbox", "grand", "--json"], env);
        assert!(ok, "{err}");
        assert!(
            out.contains("\"json\":{\"who\":\"grand\",\"n\":2}"),
            "{out}"
        );
        assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    }

    // The streaming `--all` surface keeps the same per-reader positions:
    // kid drains grand's next line, root still gets it from `--all`, and a
    // repeat `--all` by kid has nothing new for grand.
    outbox_append(&p, "grand", "{\"who\":\"grand\",\"n\":3}\n");
    let (ok, out, err) = p.run_env(&["worker", "inbox", "--all", "--json"], &kid);
    assert!(ok, "{err}");
    assert!(out.contains("\"who\":\"grand\",\"n\":3"), "{out}");
    let (ok, out, err) = p.run_env(&["worker", "inbox", "--all", "--json"], &root);
    assert!(ok, "{err}");
    assert!(out.contains("\"who\":\"grand\",\"n\":3"), "{out}");
    let (ok, out, err) = p.run_env(&["worker", "inbox", "--all", "--json"], &kid);
    assert!(ok, "{err}");
    assert!(!out.contains("\"n\":3"), "{out}");
}

/// S4/T6, messages twin of the inbox case above: the message log gets the
/// same per-reader cursor discipline, so one parent's committed read does
/// not consume the log for the other parent.
#[test]
fn messages_two_parents_read_the_same_worker_independently() {
    let p = Project::new("messages-two-readers");
    write_config(&p.dir);
    spawn_reader_tree(&p);
    for text in ["first note", "second note"] {
        let (ok, _, err) = p.run(&["worker", "send", "grand", text]);
        assert!(ok, "{err}");
    }
    let root = [("MX_AGENT", "root")];
    let kid = [("MX_AGENT", "kid")];

    let (ok, out, err) = p.run_env(&["worker", "messages", "grand", "--json"], &root);
    assert!(ok, "{err}");
    assert!(out.contains("first note"), "{out}");
    assert!(out.contains("second note"), "{out}");

    // On the old shared cursor this second read returned nothing.
    let (ok, out, err) = p.run_env(&["worker", "messages", "grand", "--json"], &kid);
    assert!(ok, "{err}");
    assert!(out.contains("first note"), "{out}");
    assert!(out.contains("second note"), "{out}");

    // A committed reader is not handed the same lines again.
    let (ok, out, err) = p.run_env(&["worker", "messages", "grand", "--json"], &kid);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");

    // A later message reaches each reader once, independently.
    let (ok, _, err) = p.run(&["worker", "send", "grand", "third note"]);
    assert!(ok, "{err}");
    for env in [&kid, &root] {
        let (ok, out, err) = p.run_env(&["worker", "messages", "grand", "--json"], env);
        assert!(ok, "{err}");
        assert!(out.contains("third note"), "{out}");
        assert!(!out.contains("first note"), "{out}");
        assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    }
}

/// The read boundary, from both sides in one test: `worker list` is the
/// project-wide view (an orchestrator needs to see every worker to avoid
/// spawning a duplicate), and `worker children` is the scoped one (a child has
/// no business enumerating its cousins). `mx worker children` refuses a name
/// outside the caller's subtree; `list` never asks who is calling.
#[test]
fn list_is_project_wide_where_children_is_scoped() {
    let p = Project::new("read-boundary");
    write_config(&p.dir);
    // Two independent roots, each with one child.
    spawn_one(&p, "alpha");
    spawn_one(&p, "beta");
    // The parent is whoever is calling: MX_AGENT, exactly as a worker's own
    // shell sees it.
    let (ok, _out, err) = p.run_env(
        &["worker", "spawn", "--name", "alpha-kid", "--task", "x"],
        &[("MX_AGENT", "alpha"), ("MX_ACTOR", "alpha")],
    );
    assert!(ok, "{err}");
    // The parent is whoever is calling: MX_AGENT, exactly as a worker's own
    // shell sees it.
    let (ok, _out, err) = p.run_env(
        &["worker", "spawn", "--name", "beta-kid", "--task", "x"],
        &[("MX_AGENT", "beta"), ("MX_ACTOR", "beta")],
    );
    assert!(ok, "{err}");

    // From inside alpha's subtree, `list` still sees beta's branch.
    let (ok, out, _err) = p.run_env(&["worker", "list"], &[("MX_AGENT", "alpha")]);
    assert!(ok);
    for name in ["alpha", "alpha-kid", "beta", "beta-kid"] {
        assert!(out.contains(name), "list hid {name} from a worker: {out}");
    }

    // `children` on its own parent answers the subtree...
    let (ok, out, _err) = p.run_env(&["worker", "children", "alpha"], &[("MX_AGENT", "alpha")]);
    assert!(ok);
    assert!(out.contains("alpha-kid"), "{out}");
    assert!(
        !out.contains("beta-kid"),
        "children escaped the subtree: {out}"
    );

    // ...and refuses to name another branch at all.
    let (ok, _out, err) = p.run_env(&["worker", "children", "beta"], &[("MX_AGENT", "alpha")]);
    assert!(!ok, "children answered for a foreign branch");
    assert!(
        err.contains("subtree") || err.contains("out of range"),
        "{err}"
    );
}

/// One unreadable outbox costs its own entry, not the report: the cursors of the
/// workers before it are saved by then.
#[test]
fn inbox_all_json_survives_an_unreadable_outbox() {
    if running_as_root("an unreadable outbox") {
        return;
    }
    let p = Project::new("inbox-unreadable");
    write_config(&p.dir);
    for name in ["a", "b", "c"] {
        spawn_one(&p, name);
        outbox_append(&p, name, "{\"n\":1}\n");
    }
    let locked = p.dir.join("sandbox/b/OUTBOX.jsonl");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let (ok, out, err) = p.run(&["worker", "inbox", "--all", "--json"]);
    assert!(!ok, "{out}");
    assert_eq!(out.matches("\"line\":").count(), 2, "{out}");
    assert!(out.contains("\"b\":{\"cursor\":null"), "{out}");
    assert!(out.contains("\"error\":"), "{out}");
    assert!(out.trim_end().ends_with("}}"), "{out}");
    assert!(err.contains("1 worker(s) could not be read"), "{err}");
}

/// A worker of another project has no name here. What it reads stays unread for
/// the orchestrator, whose cursor the default one is.
#[test]
fn inbox_from_a_pane_without_a_record_leaves_the_cursor_alone() {
    let p = Project::new("inbox-nameless");
    write_config(&p.dir);
    spawn_one(&p, "writer");
    outbox_append(&p, "writer", "{\"n\":1}\n");
    let root = p.dir.display().to_string();
    let read = [
        "--root",
        root.as_str(),
        "worker",
        "inbox",
        "--all",
        "--json",
    ];
    let foreign = [("MX_WORKER", "stranger"), ("MX_PROJECT", "/")];
    let (ok, out, err) = p.run_env(&read, &foreign);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    let (ok, out, err) = p.run(&read);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
}
