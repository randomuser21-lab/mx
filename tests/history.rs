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
