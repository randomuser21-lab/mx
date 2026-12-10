//! `submit-result` coherence (T7 / comm06): a refused status transition
//! must not leave an orphan outbox line behind, and a status is only
//! affirmed once the registry record actually carries it.
//!
//! RED on the pre-fix tree, by reading `cmd_submit_result`: it appended
//! the result line first and called `set_status` afterwards, so a worker
//! already `done` submitting `--fail` got its refusal from `set_status`
//! *after* a contradictory `error` line had landed in its outbox. The
//! repli-canal cases pin the second half: when `set_status` can only
//! queue the report in the status channel, the CLI/MCP surfaces used to
//! print the requested status as already applied.

mod common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

/// The on-disk record for a `write_record` fixture (file stem is the name).
fn fixture_record(p: &Project, name: &str) -> String {
    fs::read_to_string(p.dir.join(".mx/workers").join(format!("{name}.json"))).unwrap()
}

/// Whether an on-disk record text carries `status`.
///
/// On-disk records are pretty-printed (`"status": "done"`, the shape
/// `registry::write::to_json` writes), while a `write_record` fixture
/// starts compact (`"status":"done"`) and only turns pretty once mx
/// rewrites it. Accepting either spelling asserts the same persisted
/// value; it is not a format check. This mirrors the name lookup in
/// `tests/policy.rs`, which accepts both spellings for the same reason.
/// Searches over outbox lines and `list --json` output stay compact-only:
/// those producers (`inbox::result_line`, `to_json_line`) are compact.
fn record_has_status(text: &str, status: &str) -> bool {
    text.contains(&format!("\"status\":\"{status}\""))
        || text.contains(&format!("\"status\": \"{status}\""))
}

/// The record path of a spawned worker, found by content as the lifecycle
/// suites do (the file name is a derived stem, not the worker name).
/// Spawned records are pretty-printed on disk (`"name": "queuew"`), so the
/// compact spelling alone never matches them (see `record_has_status`).
fn spawned_record(p: &Project, name: &str) -> PathBuf {
    fs::read_dir(p.dir.join(".mx/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("json")
                && fs::read_to_string(path).is_ok_and(|text| {
                    text.contains(&format!("\"name\":\"{name}\""))
                        || text.contains(&format!("\"name\": \"{name}\""))
                })
        })
        .unwrap()
}

/// Make the registry lock un-acquirable (a directory where the lock file
/// belongs) so `set_status` takes its channel fallback: the report is
/// queued in `.mx/status/<stem>.status` for the host to merge, and the
/// record on disk keeps its old status. Returns the lock path to undo.
fn break_registry_lock(p: &Project) -> PathBuf {
    let lock = p.dir.join(".mx/workers.lock");
    let _ = fs::remove_file(&lock);
    fs::create_dir(&lock).unwrap();
    lock
}

/// Only valid for a spawned record: its file stem is the canonical
/// `file_stem(name)` the registry derives the channel name from
/// (`registry::status_channel`). A `write_record` fixture such as
/// `queuew.json` keeps that stem as its channel name in this helper but
/// mx queues to `queuew-<hash>.status`, so a fixture would look unqueued.
fn status_channel(p: &Project, record: &Path) -> PathBuf {
    let stem = record.file_stem().unwrap().to_str().unwrap();
    p.dir.join(".mx/status").join(format!("{stem}.status"))
}

/// A refused transition (`registry::record`: Direct writes may only move
/// a running/waiting worker, or restate a settable status identically)
/// appends nothing: no new outbox file, and a pre-existing legitimate
/// line is byte-identical afterwards.
#[test]
fn submit_result_refused_transition_appends_no_outbox_line() {
    let p = Project::new("w2-submit-refused");
    write_config(&p.dir);
    let cases = [
        ("donw", "done", "--fail"),
        ("errw", "error", "--ok"),
        ("pauw", "paused", "--ok"),
        ("penw", "pending", "--ok"),
        ("denw", "denied", "--fail"),
        ("kilw", "killed", "--ok"),
    ];
    for (name, status, _) in cases {
        write_record(
            &p.dir,
            &format!("{name}.json"),
            name,
            &format!("mx-{name}"),
            "claude",
            status,
            "x",
            "",
        );
    }
    // A legitimate earlier line: the refusal below must not add to it.
    let prior = "{\"kind\":\"result\",\"ok\":true,\"status\":\"done\",\"summary\":\"first\"}\n";
    outbox_append(&p, "donw", prior);

    for (name, status, flag) in cases {
        let (ok, out, err) = p.run(&[
            "worker",
            "submit-result",
            name,
            flag,
            "--summary",
            "contradictory",
        ]);
        assert!(!ok, "{name} ({status}) submit {flag} must be refused: {out}");
        assert!(
            err.contains("status transition") && err.contains("refused"),
            "{name} refusal must name the transition: {err}"
        );
        assert!(
            record_has_status(&fixture_record(&p, name), status),
            "{name} record moved on a refused submit"
        );
        let outbox = p.dir.join("sandbox").join(name).join("OUTBOX.jsonl");
        if name == "donw" {
            assert_eq!(
                fs::read_to_string(&outbox).unwrap(),
                prior,
                "refused submit appended an orphan line"
            );
        } else {
            assert!(!outbox.exists(), "{name}: refused submit created an outbox");
        }
    }
}

/// The accepted path is unchanged: one durable line, the terminal
/// status on the record, and the historical printed line. An identity
/// re-submit (`done -> done`) stays legal and appends its own line.
#[test]
fn submit_result_accepted_transition_is_unchanged() {
    let p = Project::new("w2-submit-accepted");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, out, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "wrote it",
        "--files",
        "src/a.rs",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("reporter done"), "{out}");
    let outbox = p.dir.join("sandbox/reporter/OUTBOX.jsonl");
    assert!(out.contains(outbox.to_str().unwrap()), "{out}");
    let text = fs::read_to_string(&outbox).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("\"ok\":true"), "{text}");
    assert!(text.contains("\"status\":\"done\""), "{text}");
    assert!(text.contains("\"summary\":\"wrote it\""), "{text}");
    assert!(text.contains("\"files\":[\"src/a.rs\"]"), "{text}");

    assert!(
        record_has_status(
            &fs::read_to_string(spawned_record(&p, "reporter")).unwrap(),
            "done"
        ),
        "accepted submit did not persist the status"
    );

    let (ok, _out, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "again",
    ]);
    assert!(ok, "done -> done identity resubmit must stay legal: {err}");
    let text = fs::read_to_string(&outbox).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.contains("\"summary\":\"again\""), "{text}");
}

/// MCP parity: `set_worker_status` refuses the same transitions CLI
/// `set_status` refuses (record untouched, nothing affirmed) and keeps
/// its historical success wording on a legal write.
#[test]
fn mcp_set_worker_status_matches_the_cli_gate() {
    let p = Project::new("w2-submit-mcp");
    write_config(&p.dir);
    write_record(
        &p.dir,
        "donw.json",
        "donw",
        "mx-donw",
        "claude",
        "done",
        "x",
        "",
    );
    write_record(
        &p.dir,
        "runw.json",
        "runw",
        "mx-runw",
        "claude",
        "running",
        "x",
        "",
    );

    let refused = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"donw\",\"status\":\"error\"}}}\n",
    );
    assert!(refused.contains("\"isError\":true"), "{refused}");
    assert!(refused.contains("refused"), "{refused}");
    assert!(!refused.contains("is now"), "{refused}");
    assert!(
        record_has_status(&fixture_record(&p, "donw"), "done"),
        "refused MCP write moved the record"
    );

    let accepted = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"runw\",\"status\":\"done\"}}}\n",
    );
    assert!(accepted.contains("\"isError\":false"), "{accepted}");
    assert!(accepted.contains("runw is now done"), "{accepted}");
    assert!(
        record_has_status(&fixture_record(&p, "runw"), "done"),
        "accepted MCP write did not persist"
    );
}

/// Channel fallback (read-only caller): the report is queued, not
/// merged, so the CLI must say so instead of printing `done` as fact.
/// The next listing merges the channel and only then is `done` true.
#[test]
fn queued_status_fallback_is_not_affirmed_until_the_merge() {
    let p = Project::new("w2-submit-queued-cli");
    write_config(&p.dir);
    spawn_one(&p, "queuew");
    let record = spawned_record(&p, "queuew");
    let channel = status_channel(&p, &record);
    let lock = break_registry_lock(&p);

    let (ok, out, err) = p.run(&["worker", "status", "queuew", "done"]);
    fs::remove_dir(&lock).unwrap();
    assert!(ok, "a queued self-report still succeeds: {err}");
    assert!(out.contains("queued"), "{out}");
    assert_ne!(out.trim(), "queuew done", "{out}");
    assert!(
        record_has_status(&fs::read_to_string(&record).unwrap(), "running"),
        "record already moved before any merge"
    );
    let queued = fs::read_to_string(&channel).unwrap();
    assert!(queued.starts_with("done\n"), "{queued}");

    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let listing_tail = json.split("\"name\":\"queuew\"").nth(1).unwrap();
    assert!(
        listing_tail.contains("\"status\":\"done\""),
        "{listing_tail}"
    );
    assert!(!channel.exists(), "merged channel was left behind");
}

/// Same fallback through `submit-result`: the line lands (the gate
/// passed on the running record), the status report queues, and the
/// printed line must not affirm `done` until the merge applies it.
#[test]
fn queued_submit_fallback_is_not_affirmed_until_the_merge() {
    let p = Project::new("w2-submit-queued-submit");
    write_config(&p.dir);
    spawn_one(&p, "qsubmit");
    let record = spawned_record(&p, "qsubmit");
    let channel = status_channel(&p, &record);
    let lock = break_registry_lock(&p);

    let (ok, out, err) = p.run(&[
        "worker",
        "submit-result",
        "qsubmit",
        "--summary",
        "queued result",
    ]);
    fs::remove_dir(&lock).unwrap();
    assert!(ok, "{err}");
    assert!(out.contains("queued"), "{out}");
    assert_ne!(out.trim(), "qsubmit done", "{out}");
    let outbox = p.dir.join("sandbox/qsubmit/OUTBOX.jsonl");
    let text = fs::read_to_string(&outbox).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("\"status\":\"done\""), "{text}");
    assert!(
        record_has_status(&fs::read_to_string(&record).unwrap(), "running"),
        "record already moved before any merge"
    );
    assert!(channel.is_file(), "status report was not queued");

    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let qsubmit = json.split("\"name\":\"qsubmit\"").nth(1).unwrap();
    assert!(qsubmit.contains("\"status\":\"done\""), "{qsubmit}");
    assert!(!channel.exists(), "merged channel was left behind");
}

/// Same fallback through MCP: `set_worker_status` reports the queued
/// report as queued, never as `is now done`.
#[test]
fn queued_mcp_status_fallback_is_not_affirmed_until_the_merge() {
    let p = Project::new("w2-submit-queued-mcp");
    write_config(&p.dir);
    // Spawn, not a `write_record` fixture: the status channel is named
    // after the canonical `file_stem(name)`, which only a spawned record's
    // file name carries. With `queuew.json` the queued report would land
    // in `queuew-<hash>.status` while `status_channel` looked for
    // `queuew.status`, and the merge below would still find it by name.
    spawn_one(&p, "queuew");
    let record = spawned_record(&p, "queuew");
    let channel = status_channel(&p, &record);
    let lock = break_registry_lock(&p);

    let out = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"queuew\",\"status\":\"done\"}}}\n",
    );
    fs::remove_dir(&lock).unwrap();
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("queued"), "{out}");
    assert!(!out.contains("is now done"), "{out}");
    assert!(
        record_has_status(&fs::read_to_string(&record).unwrap(), "running"),
        "record already moved before any merge"
    );
    assert!(channel.is_file(), "status report was not queued");

    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let listing_tail = json.split("\"name\":\"queuew\"").nth(1).unwrap();
    assert!(
        listing_tail.contains("\"status\":\"done\""),
        "{listing_tail}"
    );
    assert!(!channel.exists(), "merged channel was left behind");
}
