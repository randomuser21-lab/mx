//! `wait` exit codes (T8 / comm07 P2-2 + comm03): a wait that did not
//! complete must not read as a success.
//!
//! RED on the pre-fix tree, by reading `worker::wait` and its caller: a
//! worker killed with `--forget` mid-wait simply vanished from the next
//! listing: `finished: none. pending: none` and a quiet success (or, for
//! an objective/parent scope, a false `no worker matches` error). The CLI
//! also re-derived its exit code by parsing `pending:` out of the report
//! text and comparing elapsed wall time with the timeout.
//!
//! The pins below: a worker that disappears or is respawned mid-wait is
//! named under `disappeared:` and the CLI exits 1; a matched-then-
//! disappeared scope is reported as such, never as an empty scope.

mod common;

use common::*;
use std::fs;

/// The record file of a spawned worker, found by content: the file
/// name is a derived stem, not the worker name. Spawned records
/// are pretty-printed on disk (`"name": "vanish"`).
fn record_file(p: &Project, name: &str) -> std::path::PathBuf {
    fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("json")
                && fs::read_to_string(path).is_ok_and(|text| {
                    text.contains(&format!("\"name\": \"{name}\""))
                        || text.contains(&format!("\"name\":\"{name}\""))
                })
        })
        .unwrap_or_else(|| panic!("no record file for {name}"))
}

/// Rewrite one scalar field of a record in place: locate `"field"`,
/// skip the colon and any whitespace, then replace the quoted
/// string or the number that follows.
fn rewrite_record_field(p: &Project, name: &str, field: &str, replacement: &str) {
    let path = record_file(p, name);
    let text = fs::read_to_string(&path).unwrap();
    let needle = format!("\"{field}\"");
    let at = text
        .find(&needle)
        .unwrap_or_else(|| panic!("{field} missing: {text}"));
    let rest = &text[at + needle.len()..];
    let colon = rest.find(':').expect("field without colon");
    let value_at = at + needle.len() + colon + 1;
    let tail = text[value_at..].trim_start();
    let skip = text[value_at..].len() - tail.len();
    let value_at = value_at + skip;
    let end = if let Some(after_quote) = tail.strip_prefix('"') {
        after_quote.find('"').expect("unterminated string field") + 2
    } else {
        tail.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len())
    };
    let mut rewritten = text[..value_at].to_string();
    rewritten.push_str(replacement);
    rewritten.push_str(&text[value_at + end..]);
    fs::write(&path, rewritten).unwrap();
}

/// A worker killed with `--forget` mid-wait is gone from the next
/// listing. The CLI must say so in the report and exit 1, instead
/// of `finished: none. pending: none` at exit 0.
#[test]
fn cli_wait_reports_a_worker_that_disappears_mid_wait() {
    let p = Project::new("w3-wait-cli-vanish");
    write_config(&p.dir);
    spawn_one(&p, "vanish");
    let mut child = p.start(&["worker", "wait", "vanish", "--timeout", "30"]);
    // Several ticks in: the wait has seen the worker and is
    // blocked on it (a named wait never idle-settles).
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        child.try_wait().unwrap().is_none(),
        "wait returned before its worker disappeared"
    );
    let (ok, _, err) = p.run(&["worker", "kill", "vanish", "--forget"]);
    assert!(ok, "{err}");
    let collecting = std::time::Instant::now();
    let output = child.wait_with_output().unwrap();
    let collected = collecting.elapsed();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err_out = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "a disappeared worker must not read as a successful wait: {out} {err_out}"
    );
    assert!(
        out.contains("disappeared: vanish"),
        "the report must name the disappeared worker: {out} {err_out}"
    );
    assert!(
        collected < std::time::Duration::from_secs(20),
        "wait did not end promptly on the disappearance: {out}"
    );
}

/// `kill --forget` closes the session first and removes the record after. A
/// wait that looks in between sees a session that is gone, which must not end
/// it as a finished worker.
#[test]
fn cli_wait_does_not_take_a_kill_in_progress_for_an_exit() {
    let p = Project::new("w3-wait-cli-half-killed");
    write_config(&p.dir);
    spawn_one(&p, "half");
    let record = record_file(&p, "half");
    let child = p.start(&["worker", "wait", "half", "--timeout", "30"]);
    p.set_fake_sessions("");
    // The wait logs the exit on the tick that sees it.
    let events = state_dir(&p.dir).join("events.jsonl");
    let started = std::time::Instant::now();
    while !fs::read_to_string(&events).is_ok_and(|log| log.contains("exited")) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "the wait never saw the session gone"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    fs::remove_file(record).unwrap();
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{out}");
    assert!(out.contains("disappeared: half"), "{out}");
}

/// A same-name respawn mid-wait replaces the incarnation the wait
/// saw (`created` changes; the session name does not). The
/// original worker's outcome is lost even though the name is
/// still there and finishes: the wait must report the
/// disappearance and exit 1, never a quiet success for the new
/// incarnation.
#[test]
fn cli_wait_reports_a_respawned_same_name_worker_as_disappeared() {
    let p = Project::new("w3-wait-cli-respawn");
    write_config(&p.dir);
    spawn_one(&p, "phoenix");
    let mut child = p.start(&["worker", "wait", "phoenix", "--timeout", "30"]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        child.try_wait().unwrap().is_none(),
        "wait returned before the respawn"
    );
    let path = record_file(&p, "phoenix");
    let text = fs::read_to_string(&path).unwrap();
    let created_at = text.find("\"created\"").expect("created field");
    let digits_at = text[created_at..]
        .find(|c: char| c.is_ascii_digit())
        .map(|offset| created_at + offset)
        .expect("created value");
    let created_end = text[digits_at..]
        .find(|c: char| !c.is_ascii_digit())
        .map_or(text.len(), |offset| digits_at + offset);
    let created: u64 = text[digits_at..created_end].parse().unwrap();
    let mut rewritten = text[..digits_at].to_string();
    rewritten.push_str(&(created + 100_000).to_string());
    rewritten.push_str(&text[created_end..]);
    fs::write(&path, rewritten).unwrap();
    // Let several ticks see the new incarnation still running:
    // the wait stays blocked (the new worker is watched), and its
    // `(created, session)` no longer matches the incarnation first
    // seen, which the final report reads as disappeared.
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(
        child.try_wait().unwrap().is_none(),
        "wait returned over the still-running respawned worker"
    );
    let (ok, _, err) = p.run(&["worker", "status", "phoenix", "done"]);
    assert!(ok, "{err}");
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err_out = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "a respawned-away worker must not read as a successful wait: {out} {err_out}"
    );
    assert!(
        out.contains("disappeared: phoenix"),
        "the report must name the disappeared incarnation: {out} {err_out}"
    );
    assert!(out.contains("finished: phoenix"), "{out} {err_out}");
}

/// Scoped half of comm03: an objective-scoped worker that matched
/// and then disappears must be reported as disappeared, not
/// collapsed into the false `no worker matches` error a scope
/// that never matched gets (that error is unchanged and pinned
/// in tests/team.rs).
#[test]
fn cli_scoped_wait_reports_a_disappeared_worker_not_no_match() {
    let p = Project::new("w3-wait-cli-scoped-vanish");
    write_config(&p.dir);
    spawn_one(&p, "scopedgone");
    rewrite_record_field(&p, "scopedgone", "objective", "\"goneobj\"");
    let mut child = p.start(&[
        "worker",
        "wait",
        "--objective",
        "goneobj",
        "--timeout",
        "30",
    ]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(
        child.try_wait().unwrap().is_none(),
        "scoped wait returned before its worker disappeared"
    );
    let (ok, _, err) = p.run(&["worker", "kill", "scopedgone", "--forget"]);
    assert!(ok, "{err}");
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err_out = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "a disappeared scoped worker must exit non-zero: {out} {err_out}"
    );
    assert!(
        out.contains("disappeared: scopedgone"),
        "the report must name the disappeared worker: {out} {err_out}"
    );
    assert!(
        !err_out.contains("no worker matches"),
        "a matched-then-disappeared scope is not an empty scope: {err_out}"
    );
}

/// Ends that land together are all in the one report, the good and the bad: a
/// caller that was told of one of them only would wait for the others forever.
/// The grace a missing worker is given holds the wait open meanwhile.
#[test]
fn cli_wait_reports_every_end_that_lands_together() {
    let p = Project::new("w3-wait-cli-together");
    write_config(&p.dir);
    for name in ["one", "two", "gone", "slow"] {
        spawn_one(&p, name);
    }
    let before = p.logged().lines().count();
    let child = p.start(&[
        "worker",
        "wait",
        "one",
        "two",
        "gone",
        "slow",
        "--timeout",
        "30",
    ]);
    // Its first look at the panes comes after its first look at the records.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while p.logged().lines().count() == before {
        assert!(std::time::Instant::now() < deadline, "wait never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    fs::remove_file(record_file(&p, "gone")).unwrap();
    for name in ["one", "two"] {
        rewrite_record_field(&p, name, "status", "\"done\"");
    }
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(!output.status.success(), "a worker was lost: {out}");
    assert!(out.contains("finished: one, two. pending: slow."), "{out}");
    assert!(out.contains("disappeared: gone"), "{out}");
}
