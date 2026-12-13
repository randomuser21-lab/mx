mod common;

use common::*;
use std::fs;

/// Every mx invocation leaves a `call`/`exit` pair in the global history, and
/// every error is mirrored there, so a report can reconstruct what was run and
/// what failed across all projects.
#[test]
fn history_records_calls_exits_and_errors() {
    let p = Project::new("history");

    let (ok, _, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    // A command that fails before doing anything: --lines needs a number.
    let (ok, _, _) = p.run(&["log", "--lines", "notanumber"]);
    assert!(!ok, "expected the bad --lines to fail");

    let (ok, out, err) = p.run(&["history"]);
    assert!(ok, "{err}");
    assert!(out.contains("call worker list"), "{out}");
    assert!(out.contains("exit code=0"), "{out}");
    assert!(out.contains("error"), "the failure was not mirrored: {out}");

    // The trail lives under the isolated state home, not the real HOME.
    let (ok, path, _) = p.run(&["history", "--path"]);
    assert!(ok);
    assert!(path.contains("state-home"), "{path}");
}

/// `--path` is the one form that needs no file, so it must answer before the
/// existence check: it used to be the only form that failed in a project that
/// was never initialised, while `mx history --path` printed a path that did not
/// exist yet. The two pages state the same contract.
#[test]
fn log_path_answers_before_the_log_exists() {
    let p = Project::new("log-path");
    // Deliberately no write_config: this is a project with no state directory
    // at all, the case where `log --path` used to be the only form that failed.
    assert!(!p.dir.join(".mx").exists(), "fixture must start uninitialised");
    let (ok, out, err) = p.run(&["log", "--path"]);
    assert!(ok, "{err}");
    assert!(out.trim_end().ends_with("mx.log"), "{out}");
    // The read itself still says there is nothing to read, and no longer calls
    // the *directory* "no log".
    let (ok, _, err) = p.run(&["log"]);
    assert!(!ok);
    assert!(err.contains("no log yet"), "{err}");
    assert!(err.contains("mx.log") || err.contains("state"), "{err}");
}

/// A closed pipe is not a failure: `mx log | head` used to panic with
/// "failed printing to stdout: Broken pipe" and exit 101, so every report
/// command broke under `head`. The pipe has to be really closed for this, so
/// the test needs a log big enough that one `write` cannot fit in the pipe
/// buffer.
#[test]
fn a_closed_stdout_pipe_is_not_a_failure() {
    let p = Project::new("log-epipe");
    write_config(&p.dir);
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    let mut log = String::new();
    for i in 0..200_000 {
        log.push_str(&format!("2026-01-01T00:00:00Z pid=1 info line {i}\n"));
    }
    fs::write(p.dir.join(".mx/mx.log"), log).unwrap();

    let script = format!(
        "{} log --lines 100000 | head -1",
        common::mx().display()
    );
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(script)
        .current_dir(&p.dir)
        .env("MX_STATE_MODE", "local")
        .env("HOME", p.dir.join("test-home"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "mx log under `head` failed: {err}"
    );
    assert!(!err.contains("Broken pipe"), "the panic leaked: {err}");
}

/// The log readers are a report surface an agent parses: `--json` has a shape
/// and `-n` is a cap, and neither had a behavioural test (only the usage
/// refusals were pinned).
#[test]
fn log_and_history_json_have_a_shape_and_lines_is_a_cap() {
    let p = Project::new("log-json");
    write_config(&p.dir);
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    let body: String = (0..50)
        .map(|i| format!("2026-01-01T00:00:{:02}Z pid=1 info line {i}\n", i % 60))
        .collect();
    fs::write(p.dir.join(".mx/mx.log"), &body).unwrap();

    let (ok, out, err) = p.run(&["log", "--json", "--lines", "3"]);
    assert!(ok, "{err}");
    let out = out.trim();
    assert!(out.starts_with('{') && out.ends_with('}'), "{out}");
    assert!(out.contains("\"path\":"), "{out}");
    assert!(out.contains("\"lines\":["), "{out}");
    // Three lines asked for, three delivered: the cap is real.
    assert_eq!(out.matches("line ").count(), 3, "{out}");
    assert!(out.contains("line 49"), "the tail, not the head: {out}");

    // The bare form and `-n` agree with it.
    let (ok, plain, err) = p.run(&["log", "-n", "2"]);
    assert!(ok, "{err}");
    assert_eq!(plain.lines().count(), 2, "{plain}");

    // `--path` prints only the location, and `--json` with it is a refusal.
    let (ok, path, err) = p.run(&["log", "--path"]);
    assert!(ok, "{err}");
    assert!(path.trim_end().ends_with("mx.log"), "{path}");
    let (ok, _, err) = p.run(&["log", "--json", "--path"]);
    assert!(!ok, "the two are exclusive");
    assert!(err.contains("exclusive"), "{err}");
}

/// `mx back` names its refusals: no configured orchestrator session is an
/// error, and a surplus argument is not silently dropped.
#[test]
fn back_refuses_a_missing_target_and_a_surplus_argument() {
    let p = Project::new("back-refuse");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["back", "one", "two"]);
    assert!(!ok);
    assert!(err.contains("unexpected argument `two`"), "{err}");

    // No session configured and none exported: the message says how to pass one.
    let (ok, _, err) = p.run_env(&["back"], &[("MX_ORCHESTRATOR", "")]);
    assert!(!ok);
    assert!(err.contains("mx back SESSION"), "{err}");
}
