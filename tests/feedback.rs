mod common;

use std::fs;
use common::*;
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
    assert!(line.ends_with("}"), "{line}");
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
    assert!(ok, "{err}");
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

/// The whole point of the mapping: a `parent-only` worker holds exactly
/// `message_parent`, so reporting is the one thing it must be able to do.
/// `mx worker status` stays refused — that is why the brief no longer tells a
/// restricted worker to finish with it.
#[test]
fn a_parent_only_worker_can_report_but_cannot_set_a_status() {
    let p = Project::new("submit-parent-only");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "quiet",
        "--task",
        "y",
        "--mx-tools",
        "parent-only",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "quiet"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "status", "done"], &env);
    assert!(!ok);
    assert!(err.contains("set_worker_status"), "{err}");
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

    // The MCP tool is the same read: `read_worker` with inbox:true.
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "second report",
    ]);
    assert!(ok, "{err}");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"read_worker\",\"arguments\":{\"name\":\"reporter\",\"inbox\":true}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("second report"), "{out}");
    assert!(out.contains("Outbox:"), "{out}");
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("Cursor: "), "{out}");
    assert!(out.contains("\\n\\n[]"), "second read must be empty: {out}");
}

/// A worker with no outbox is an empty read, and a terminal read still works
/// on the same worker: `inbox` is a mode, not a replacement.
#[test]
fn read_worker_inbox_without_an_outbox_is_empty_not_an_error() {
    let p = Project::new("submit-no-outbox");
    write_config(&p.dir);
    spawn_one(&p, "silent");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"read_worker\",\"arguments\":{\"name\":\"silent\",\"inbox\":true}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("Cursor: null"), "{out}");
    assert!(out.contains("\\n\\n[]"), "{out}");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"read_worker\",\"arguments\":{\"name\":\"silent\"}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("hello from fake pane"), "{out}");
}

/// A status a worker reported from inside a sandbox must not survive the host
/// setting one afterwards. The channel is consumed by the next refresh, and it
/// carries an older timestamp than the record it would overwrite.
#[test]
fn setting_a_status_on_the_host_clears_a_stale_channel() {
    let p = Project::new("status-stale");
    write_config(&p.dir);
    spawn_one(&p, "quiet");
    let record = fs::read_dir(p.dir.join(".multiplexeur/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = p
        .dir
        .join(".multiplexeur/status")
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

/// The objective is one document a whole team shares: the slug lands on the
/// record, the text reaches the worker's brief, and `--objective` accepts any
/// spelling of the same name.
#[test]
fn report_feedback_stores_report_and_context_for_any_policy() {
    let p = Project::new("feedback-mcp");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let file_arg = file.to_str().unwrap();

    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "api", "--task", "y"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "mute", "--task", "z", "--mx-tools", "none",
    ]);
    assert!(ok, "{err}");

    let env = [
        ("MX_AGENT", "api"),
        ("MX_PARENT", "lead"),
        ("MX_FEEDBACK_FILE", file_arg),
    ];
    let out = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"report_feedback\",\"arguments\":{\"feedback\":\"save button hangs\",\"context\":\"clicked twice after login\"}}}\n",
    );
    assert!(out.contains("\"isError\":false"), "{out}");

    // A `none` worker still reaches the tool: it is outside the gate.
    let mute = [
        ("MX_AGENT", "mute"),
        ("MX_FEEDBACK_FILE", file_arg),
    ];
    let out = mcp_call(
        &p,
        &mute,
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"report_feedback\",\"arguments\":{\"feedback\":\"no tools work\",\"context\":\"policy none\"}}}\n",
    );
    assert!(out.contains("\"isError\":false"), "{out}");

    let raw = fs::read_to_string(&file).unwrap();
    assert_eq!(raw.lines().count(), 2, "{raw}");
    assert!(raw.contains("save button hangs"), "{raw}");
    assert!(raw.contains("clicked twice after login"), "{raw}");
    assert!(raw.contains("\"worker\":\"api\""), "{raw}");
    assert!(raw.contains("\"parent\":\"lead\""), "{raw}");
    assert!(raw.contains(&format!("\"root\":\"{}\"", p.dir.display())), "{raw}");
    assert!(raw.contains("\"harness\":"), "{raw}");
    assert!(raw.contains("no tools work"), "{raw}");

    // An empty report is a business error, not a silent append.
    let out = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"report_feedback\",\"arguments\":{\"feedback\":\"   \"}}}\n",
    );
    assert!(out.contains("\"isError\":true"), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap().lines().count(), 2);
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
            "feedback", "report", "--feedback", "line one\nline two", "--context", "after deploy",
        ],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains(file_arg), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "list", "--json"], &env);
    assert!(ok, "{err}");
    assert!(out.starts_with('['), "{out}");
    assert!(out.contains("line one\\nline two"), "{out}");
    assert!(out.contains("after deploy"), "{out}");
    assert!(out.contains("\"worker\":\"writer\""), "{out}");
    assert!(out.contains("\"parent\":\"lead\""), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "list"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("worker=writer"), "{out}");
    assert!(out.contains("feedback: line one"), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "path"], &env);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), file_arg);

    // `--limit` keeps only the last N reports.
    let (ok, _, err) = p.run_env(
        &["feedback", "report", "--feedback", "second", "--stdin"],
        &env,
    );
    assert!(!ok, "a missing --feedback body with --stdin is empty: {err}");
    let (ok, _, err) = p.run_env(&["feedback", "report", "--feedback", "second"], &env);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run_env(&["feedback", "list", "--json", "--limit", "1"], &env);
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

#[test]
fn mcp_feedback_values_keep_option_looking_tokens() {
    let p = Project::new("feedback-opaque-mcp");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let env = [("MX_FEEDBACK_FILE", file.to_str().unwrap())];
    let out = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"report_feedback\",\"arguments\":{\"feedback\":\"--objective --parent stay\",\"context\":\"cmd: mx worker wait --objective\"}}}\n",
    );
    assert!(out.contains("\"isError\":false"), "{out}");

    let raw = fs::read_to_string(&file).unwrap();
    assert!(raw.contains("--objective --parent stay"), "{raw}");
    assert!(raw.contains("cmd: mx worker wait --objective"), "{raw}");
}

/// The completion channel is outside the policy: a `none` worker has no tools,
/// but it must still be able to end, or every wait on it blocks forever.
#[test]
fn a_none_worker_can_still_submit_its_result() {
    let p = Project::new("submit-none");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "mute", "--task", "y", "--mx-tools", "none",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "mute"), ("MX_PARENT", "lead")];

    // The status verb stays gated...
    let (ok, _, err) = p.run_env(&["worker", "status", "done"], &env);
    assert!(!ok);
    assert!(err.contains("set_worker_status"), "{err}");
    // ...but reporting a result does not.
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
