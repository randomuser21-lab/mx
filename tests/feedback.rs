mod common;

use common::*;
use std::fs;
#[test]
fn submit_result_writes_a_line_then_the_status() {
    let p = Project::new("submit-result");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, out, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "wrote the parser",
        "--files",
        "src/a.rs, src/b.rs",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("reporter done"), "{out}");
    let outbox = p.dir.join("sandbox/reporter/OUTBOX.jsonl");
    assert!(out.contains(outbox.to_str().unwrap()), "{out}");
    let text = fs::read_to_string(&outbox).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    let line = text.trim_end();
    assert!(line.starts_with("{\"kind\":\"result\","), "{line}");
    assert!(line.contains("\"ok\":true"), "{line}");
    assert!(line.contains("\"status\":\"done\""), "{line}");
    assert!(line.contains("\"summary\":\"wrote the parser\""), "{line}");
    assert!(
        line.contains("\"files\":[\"src/a.rs\",\"src/b.rs\"]"),
        "{line}"
    );
    assert!(line.ends_with('}'), "{line}");
    // The record follows the line, and the status is terminal, so a waiting
    // parent returns.
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let reporter = json.split("\"name\":\"reporter\"").nth(1).unwrap();
    assert!(reporter.contains("\"status\":\"done\""), "{json}");
    assert!(reporter.contains("\"has_outbox\":true"), "{json}");
}

/// A failed task must not read as a success: `--fail` sets the error status and
/// says so on the line.
#[test]
fn submit_result_failure_is_recorded_as_error() {
    let p = Project::new("submit-fail");
    write_config(&p.dir);
    spawn_one(&p, "stuck");
    // CLI-04: the failure is recorded (line + error status below) and the
    // exit code reports the task outcome, so a `--fail` submit exits 1.
    let (ok, out, err) = p.run(&[
        "worker",
        "submit-result",
        "stuck",
        "--fail",
        "--summary",
        "tests red",
        "--blocked",
        "needs a decision on the schema",
    ]);
    assert!(!ok, "a --fail submit must exit non-zero: {out} {err}");
    assert!(out.contains("stuck error"), "{out}");
    let line = fs::read_to_string(p.dir.join("sandbox/stuck/OUTBOX.jsonl")).unwrap();
    assert!(line.contains("\"ok\":false"), "{line}");
    assert!(line.contains("\"status\":\"error\""), "{line}");
    assert!(
        line.contains("\"blocked\":\"needs a decision on the schema\""),
        "{line}"
    );
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        json.split("\"name\":\"stuck\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"error\""),
        "{json}"
    );
}

/// Inside a worker the name is implicit, and `--stdin` lets a long report in
/// without ever writing a second line: the reader splits on newlines.
#[test]
fn submit_result_infers_the_agent_and_folds_stdin_to_one_line() {
    let p = Project::new("submit-stdin");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    let (ok, out, err) = p.run_stdin(
        &["worker", "submit-result", "--stdin"],
        "first line\nsecond line\n",
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains("child done"), "{out}");
    let text = fs::read_to_string(p.dir.join("sandbox/child/OUTBOX.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.contains("\"summary\":\"first line second line\""),
        "{text}"
    );
    // Without a name and without an identity there is nothing to report for.
    let (ok, _, err) = p.run(&["worker", "submit-result", "--summary", "x"]);
    assert!(!ok);
    assert!(err.contains("MX_AGENT"), "{err}");
    // --stdin and --summary are two answers to the same question.
    let (ok, _, err) = p.run_env(
        &["worker", "submit-result", "--summary", "x", "--stdin"],
        &env,
    );
    assert!(!ok);
    assert!(err.contains("--stdin"), "{err}");
    let (ok, _, err) = p.run_env(&["worker", "submit-result", "--nope"], &env);
    assert!(!ok);
    assert!(err.contains("usage: mx worker submit-result"), "{err}");
}

/// A worker reports through the one completion channel: the result line and
/// the status write are one step, and nothing gates either.
#[test]
fn a_worker_can_report_and_set_its_own_status() {
    let p = Project::new("submit-parent-only");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "quiet", "--task", "y"]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "quiet"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "status", "done"], &env);
    assert!(ok, "no allowlist gates the status write: {err}");
    let (ok, out, err) = p.run_env(&["worker", "submit-result", "--summary", "answered"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("quiet done"), "{out}");
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        json.split("\"name\":\"quiet\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"done\""),
        "{json}"
    );
}

/// A status a worker reported on its own must not survive the host
/// setting one afterwards. The channel is consumed by the next refresh, and it
/// carries an older timestamp than the record it would overwrite.
#[test]
fn setting_a_status_on_the_host_clears_a_stale_channel() {
    let p = Project::new("status-stale");
    write_config(&p.dir);
    spawn_one(&p, "quiet");
    let record = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = state_dir(&p.dir)
        .join("status")
        .join(format!("{stem}.status"));
    fs::create_dir_all(channel.parent().unwrap()).unwrap();
    fs::write(&channel, "waiting\n1\n").unwrap();
    let (ok, _, err) = p.run(&["worker", "status", "quiet", "done"]);
    assert!(ok, "{err}");
    assert!(
        !channel.exists(),
        "the channel must be consumed by the write"
    );
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        json.split("\"name\":\"quiet\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"done\""),
        "{json}"
    );
}

/// The report travels back through the same cursor as any other outbox line, so
/// the parent's second read is empty rather than a duplicate.
#[test]
fn a_result_is_read_back_exactly_once() {
    let p = Project::new("submit-readback");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "done deal",
    ]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(out.contains("done deal"), "{out}");
    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 0, "{out}");
}

/// The CLI is the other end of the same channel: report, list and path.
#[test]
fn feedback_cli_reports_and_reads_the_global_box() {
    let p = Project::new("feedback-cli");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let file_arg = file.to_str().unwrap();
    let env = [
        ("MX_FEEDBACK_FILE", file_arg),
        ("MX_AGENT", "writer"),
        ("MX_PARENT", "lead"),
    ];

    let (ok, out, err) = p.run_env(
        &[
            "feedback",
            "report",
            "--feedback",
            "line one\nline two",
            "--context",
            "after deploy",
        ],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains(file_arg), "{out}");

    // SEC-02: reading the box back is the orchestrator's side of the
    // channel -- the writer who filed these reports is refused `list`.
    let read_env = [("MX_FEEDBACK_FILE", file_arg)];
    let (ok, _, err) = p.run_env(&["feedback", "list", "--json"], &env);
    assert!(!ok, "the reporting worker read the box back");
    assert!(err.contains("only the orchestrator"), "{err}");
    let (ok, out, err) = p.run_env(&["feedback", "list", "--json"], &read_env);
    assert!(ok, "{err}");
    assert!(out.starts_with('['), "{out}");
    assert!(out.contains("line one\\nline two"), "{out}");
    assert!(out.contains("after deploy"), "{out}");
    assert!(out.contains("\"worker\":\"writer\""), "{out}");
    assert!(out.contains("\"parent\":\"lead\""), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "list"], &read_env);
    assert!(ok, "{err}");
    assert!(out.contains("worker=writer"), "{out}");
    assert!(out.contains("feedback: line one"), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "path"], &read_env);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), file_arg);

    // `--limit` keeps only the last N reports.
    let (ok, _, err) = p.run_env(
        &["feedback", "report", "--feedback", "second", "--stdin"],
        &env,
    );
    assert!(
        !ok,
        "a missing --feedback body with --stdin is empty: {err}"
    );
    let (ok, _, err) = p.run_env(&["feedback", "report", "--feedback", "second"], &env);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run_env(&["feedback", "list", "--json", "--limit", "1"], &read_env);
    assert!(ok, "{err}");
    assert!(out.contains("second"), "{out}");
    assert!(!out.contains("line one"), "{out}");
}

/// A value is opaque: an agent quoting a command in its report must not lose
/// the `--flags` it contains. This is the regression the feedback box was
/// reported for, even though the truncation happened before mx saw the value.
#[test]
fn feedback_values_keep_option_looking_tokens() {
    let p = Project::new("feedback-opaque-cli");
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let context = "wait: mx worker wait rv1 --objective de-risk --root /tmp/demo --no-idle";
    let (ok, _, err) = p.run_env(
        &[
            "feedback",
            "report",
            "--feedback",
            "tokens --feedback --stdin stay",
            "--context",
            context,
        ],
        &env,
    );
    assert!(ok, "{err}");

    let raw = fs::read_to_string(&file).unwrap();
    assert!(raw.contains("tokens --feedback --stdin stay"), "{raw}");
    assert!(raw.contains(context), "{raw}");
}

/// The completion channel is always open: any worker can end, or every wait on
/// it would block forever.
#[test]
fn a_worker_can_always_submit_its_result() {
    let p = Project::new("submit-none");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "mute", "--task", "y"]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "mute"), ("MX_PARENT", "lead")];

    let (ok, out, err) = p.run_env(&["worker", "submit-result", "--summary", "done"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("mute done"), "{out}");
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        json.split("\"name\":\"mute\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"done\""),
        "{json}"
    );
}

/// Opening the completion channel to every policy must not let a worker write
/// another worker's record: the command resolves the caller, not the target.
#[test]
fn submit_result_refuses_another_workers_record() {
    let p = Project::new("submit-other");
    write_config(&p.dir);
    for name in ["lead", "other"] {
        let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
        assert!(ok, "{err}");
    }
    let (ok, _, err) = p.run_env(
        &["worker", "submit-result", "other", "--summary", "not mine"],
        &[("MX_AGENT", "lead")],
    );
    assert!(!ok);
    assert!(err.contains("may only submit its own result"), "{err}");
}

/// One report line exactly as `Entry::to_json_line` writes it, so a prune that
/// keeps a line can be compared byte for byte. The timestamps are fixed
/// fixture values (2026-11-21 and 2026-11-22 UTC), never `now`, so the test
/// does not depend on the clock.
fn feedback_line(ts: u64, worker: &str, text: &str) -> String {
    format!(
        "{{\"ts\":{ts},\"worker\":{},\"parent\":\"lead\",\"root\":\"/work\",\"session\":{},\"harness\":\"omp\",\"feedback\":{},\"context\":\"\"}}",
        json_lit(worker),
        json_lit(&format!("mx-{worker}")),
        json_lit(text)
    )
}

const NOV_21: u64 = 1_795_219_200;
const NOV_22: u64 = 1_795_305_600;

/// `--before` is the way back down from an append-only box: the reports older
/// than the date go and the newer ones survive byte for byte, so the file is
/// still the same JSONL a reader already parses.
#[test]
fn prune_by_before_keeps_the_newer_lines_byte_for_byte() {
    let p = Project::new("feedback-prune-before");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let old = feedback_line(NOV_21, "alice", "old report");
    let fresh = feedback_line(NOV_22, "alice", "new report");
    fs::write(&file, format!("{old}\n{fresh}\n")).unwrap();

    let (ok, out, err) = p.run_env(&["feedback", "prune", "--before", "2026-11-22"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("pruned 1 of 2 reports"), "{out}");
    assert!(out.contains(file.to_str().unwrap()), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap(), format!("{fresh}\n"));

    // `list` reads the same box, so the effect is visible immediately.
    let (ok, out, err) = p.run_env(&["feedback", "list", "--json"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("new report"), "{out}");
    assert!(!out.contains("old report"), "{out}");

    // A full RFC 3339 stamp means the same instant as the bare date.
    fs::write(&file, format!("{old}\n{fresh}\n")).unwrap();
    let (ok, out, err) = p.run_env(
        &["feedback", "prune", "--before", "2026-11-22T00:00:00Z"],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains("pruned 1 of 2 reports"), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap(), format!("{fresh}\n"));
}

/// `--worker` is the other axis: one worker's reports go, everyone else's stay.
#[test]
fn prune_by_worker_keeps_the_other_workers() {
    let p = Project::new("feedback-prune-worker");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let alice = feedback_line(NOV_21, "alice", "alice report");
    let bob = feedback_line(NOV_21, "bob", "bob report");
    fs::write(&file, format!("{alice}\n{bob}\n")).unwrap();

    let (ok, out, err) = p.run_env(&["feedback", "prune", "--worker", "alice"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("pruned 1 of 2 reports"), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap(), format!("{bob}\n"));
}

/// Two filters narrow each other instead of adding up: `--before D --worker W`
/// drops that worker's old reports and keeps both its newer ones and everyone
/// else's old ones.
#[test]
fn prune_filters_combine() {
    let p = Project::new("feedback-prune-combine");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let alice_old = feedback_line(NOV_21, "alice", "alice old");
    let alice_new = feedback_line(NOV_22, "alice", "alice new");
    let bob_old = feedback_line(NOV_21, "bob", "bob old");
    fs::write(&file, format!("{alice_old}\n{alice_new}\n{bob_old}\n")).unwrap();

    let (ok, out, err) = p.run_env(
        &[
            "feedback",
            "prune",
            "--before",
            "2026-11-22",
            "--worker",
            "alice",
        ],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains("pruned 1 of 3 reports"), "{out}");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        format!("{alice_new}\n{bob_old}\n")
    );
}

/// `--dry-run` is the look before the leap: it names what would go and leaves
/// the file exactly as it was, in both output shapes.
#[test]
fn prune_dry_run_leaves_the_file_alone() {
    let p = Project::new("feedback-prune-dry");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let old = feedback_line(NOV_21, "alice", "old report");
    let fresh = feedback_line(NOV_22, "alice", "new report");
    let before = format!("{old}\n{fresh}\n");
    fs::write(&file, &before).unwrap();

    let (ok, out, err) = p.run_env(
        &["feedback", "prune", "--before", "2026-11-22", "--dry-run"],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains("would drop"), "{out}");
    assert!(out.contains("old report"), "{out}");
    assert!(out.contains("would prune 1 of 2 reports"), "{out}");
    assert!(!out.contains("pruned 1 of 2"), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap(), before);

    let (ok, out, err) = p.run_env(
        &[
            "feedback",
            "prune",
            "--before",
            "2026-11-22",
            "--dry-run",
            "--json",
        ],
        &env,
    );
    assert!(ok, "{err}");
    // The whole stdout must be one JSON object: no human `would drop` line
    // before it, or a JSON reader chokes.
    let trimmed = out.trim();
    assert!(trimmed.starts_with('{') && trimmed.ends_with('}'), "{out}");
    assert_eq!(trimmed.lines().count(), 1, "extra text around JSON: {out}");
    assert!(!out.contains("would drop"), "{out}");
    assert!(out.contains("\"kept\":1"), "{out}");
    assert!(out.contains("\"dropped\":1"), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
}

/// A missing box is not an error: there is nothing to drop and nothing to
/// rewrite, so the command exits 0 and does not create the file.
#[test]
fn prune_without_a_file_exits_zero() {
    let p = Project::new("feedback-prune-missing");
    write_config(&p.dir);
    let file = p.dir.join("absent.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];

    let (ok, out, err) = p.run_env(&["feedback", "prune", "--before", "2026-11-22"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("pruned 0 of 0 reports"), "{out}");
    assert!(!file.exists(), "a prune created a box that was not there");
}

/// A prune with no filter would empty the machine's whole history, and a bad
/// date is a typo rather than a silent no-op: both are refused with the option
/// named, and neither writes.
#[test]
fn prune_refuses_an_unfiltered_or_a_bad_prune() {
    let p = Project::new("feedback-prune-refuse");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let kept = feedback_line(NOV_21, "alice", "keep me");
    fs::write(&file, format!("{kept}\n")).unwrap();

    let (ok, _, err) = p.run_env(&["feedback", "prune"], &env);
    assert!(!ok);
    assert!(
        err.contains("needs --before DATE, --worker NAME or --project DIR"),
        "{err}"
    );

    let (ok, _, err) = p.run_env(&["feedback", "prune", "--before", "last tuesday"], &env);
    assert!(!ok);
    assert!(err.contains("--before"), "{err}");

    assert_eq!(fs::read_to_string(&file).unwrap(), format!("{kept}\n"));
}

/// After a prune the box is still a box: `report` appends a valid line and
/// `list` reads both reports.
#[test]
fn report_after_a_prune_appends_valid_jsonl() {
    let p = Project::new("feedback-prune-append");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let alice = feedback_line(NOV_21, "alice", "alice report");
    let bob = feedback_line(NOV_21, "bob", "bob report");
    fs::write(&file, format!("{alice}\n{bob}\n")).unwrap();

    let (ok, _, err) = p.run_env(&["feedback", "prune", "--worker", "alice"], &env);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run_env(
        &["feedback", "report", "--feedback", "after the prune"],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains("Feedback saved"), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "list", "--json"], &env);
    assert!(ok, "{err}");
    assert!(out.starts_with('['), "{out}");
    assert!(out.contains("after the prune"), "{out}");
    assert!(out.contains("bob report"), "{out}");
    assert!(!out.contains("alice report"), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap().lines().count(), 2);
}

/// The box is one machine-wide file, so only the orchestrator may rewrite it.
/// A worker still reports (that path is deliberately ungated); it must not be
/// able to erase what every other project filed.
#[test]
fn a_worker_cannot_prune_the_box() {
    let p = Project::new("feedback-prune-gate");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [
        ("MX_FEEDBACK_FILE", file.to_str().unwrap()),
        ("MX_AGENT", "some-worker"),
    ];
    let line = feedback_line(NOV_22, "alice", "alice report");
    fs::write(&file, format!("{line}\n")).unwrap();

    let (ok, _, err) = p.run_env(&["feedback", "prune", "--before", "2026-11-22"], &env);
    assert!(!ok, "a worker pruned the box");
    assert!(err.contains("only the orchestrator prunes"), "{err}");
    assert_eq!(fs::read_to_string(&file).unwrap().lines().count(), 1);

    // Reporting stays open to that same worker.
    let (ok, _, err) = p.run_env(&["feedback", "report", "--feedback", "still a bug"], &env);
    assert!(ok, "{err}");
}

/// CLI-05: --limit 0 parses but is not positive, and --stdin beside
/// --feedback is an explicit conflict, never a silent overwrite.
#[test]
fn feedback_limit_zero_and_stdin_feedback_conflict_are_refused() {
    let p = Project::new("feedback-strict");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];

    let (ok, _, err) = p.run_env(&["feedback", "list", "--limit", "0"], &env);
    assert!(!ok);
    assert!(err.contains("invalid --limit `0`"), "{err}");
    assert!(err.contains("positive integer"), "{err}");

    let (ok, _, err) = p.run_stdin(
        &["feedback", "report", "--feedback", "typed text", "--stdin"],
        "stdin text\n",
        &env,
    );
    assert!(!ok, "--stdin and --feedback together must be refused");
    assert!(err.contains("exclusive"), "{err}");
    assert!(!file.exists(), "a refused report wrote to the box");
}

/// SEC-02: `list` and `path` read the machine-wide box, so a worker is
/// refused exactly as for `prune`. Reporting stays open to it.
#[test]
fn a_worker_cannot_read_the_feedback_box() {
    let p = Project::new("feedback-read-gate");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "quiet", "--task", "y"]);
    assert!(ok, "{err}");
    let file = p.dir.join("feedback.jsonl");
    let env = [
        ("MX_FEEDBACK_FILE", file.to_str().unwrap()),
        ("MX_AGENT", "quiet"),
    ];
    let line = feedback_line(NOV_22, "alice", "alice report");
    fs::write(&file, format!("{line}\n")).unwrap();

    for args in [&["feedback", "list"][..], &["feedback", "path"][..]] {
        let (ok, _, err) = p.run_env(args, &env);
        assert!(!ok, "a worker read the feedback box with {args:?}");
        assert!(err.contains("only the orchestrator"), "{err}");
    }
    // Reporting stays open to that same worker.
    let (ok, _, err) = p.run_env(&["feedback", "report", "--feedback", "still a bug"], &env);
    assert!(ok, "{err}");
}

/// `--worker ""` is a filter that matches every report filed from a shell, so it
/// emptied the whole box through the one path that refuses "no filter". An empty
/// name is not a name.
#[test]
fn prune_refuses_an_empty_worker_name() {
    let p = Project::new("feedback-prune-empty-worker");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    fs::write(&file, format!("{}\n", feedback_line(NOV_21, "", "keep me"))).unwrap();
    let (ok, _, err) = p.run_env(&["feedback", "prune", "--worker", ""], &env);
    assert!(!ok, "an empty name must not prune");
    assert!(err.contains("--worker needs a name"), "{err}");
    let kept = fs::read_to_string(&file).unwrap();
    assert!(kept.contains("keep me"), "the box was emptied: {kept}");
}

/// The box is machine-wide and every entry records the project it came from;
/// `--root` is how one project's reports get selected (and pruned).
#[test]
fn feedback_selects_one_projects_reports() {
    let p = Project::new("feedback-root");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let other = p.dir.join("other-project");
    fs::create_dir_all(&other).unwrap();
    let with_root = |worker: &str, text: &str, root: &str| {
        format!(
            "{{\"ts\":{NOV_21},\"worker\":{},\"parent\":\"lead\",\"root\":{},\"session\":{},\"harness\":\"omp\",\"feedback\":{},\"context\":\"\"}}",
            json_lit(worker),
            json_lit(root),
            json_lit(&format!("mx-{worker}")),
            json_lit(text)
        )
    };
    fs::write(
        &file,
        format!(
            "{}\n{}\n",
            with_root("a", "from here", p.dir.to_str().unwrap()),
            with_root("b", "from elsewhere", other.to_str().unwrap())
        ),
    )
    .unwrap();

    let here = p.dir.to_str().unwrap();
    let (ok, out, err) = p.run_env(&["feedback", "list", "--project", here], &env);
    assert!(ok, "{err}");
    assert!(out.contains("from here"), "{out}");
    assert!(!out.contains("from elsewhere"), "{out}");

    let (ok, out, err) = p.run_env(
        &[
            "feedback",
            "prune",
            "--project",
            other.to_str().unwrap(),
            "--dry-run",
        ],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains("would prune 1 of 2"), "{out}");
}

/// The box is the one machine-wide store with no project lock, so `append` and
/// `prune` take a sidecar flock: rotate+append is one critical section, and so
/// is read+filter+rewrite. A report appended between a prune's read and its
/// rename used to be acknowledged and then silently dropped.
///
/// The race window itself cannot be pinned from a test, so this pins the two
/// observable consequences: the sidecar exists after a write (the lock is on
/// the path, not next to it), and the file it guards is the one the command
/// reports.
#[test]
fn the_box_is_written_under_a_sidecar_lock() {
    let p = Project::new("feedback-lock");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let (ok, _, err) = p.run_env(&["feedback", "report", "--feedback", "locked"], &env);
    assert!(ok, "{err}");
    let lock = p.dir.join("feedback.jsonl.lock");
    assert!(lock.is_file(), "append did not take the box lock");

    // Prune rewrites under the same lock and leaves the file readable.
    let (ok, _, err) = p.run_env(&["feedback", "prune", "--worker", "nobody"], &env);
    assert!(ok, "{err}");
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("locked"), "{text}");
}
