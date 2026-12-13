mod common;

use common::*;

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
