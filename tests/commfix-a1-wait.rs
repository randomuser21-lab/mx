//! A1-5 (CLI half): the `mx worker wait` report and its exit code.
//!
//! Every wait answers on one CLI surface now, so these pins cover the
//! verdict words the caller scripts against: a named wait that finished
//! exits 0 and names the worker under `finished:`; one that reaches its
//! deadline with the worker still running exits 1 and keeps it under
//! `pending:`; a wedged pane (a diagnosed cause in the pane tail) ends
//! the wait early under `errors:` and stays a success, because the
//! caller's own rule settled it. The disappeared and respawned cases
//! live in `commfix-w3-wait`.

mod common;

use common::*;

/// Finished workers: exit 0, the summary names them, and the historical
/// report text is unchanged.
#[test]
fn finished_wait_exits_zero_and_reports_the_status() {
    let p = Project::new("a1-wait-finished");
    write_config(&p.dir);
    spawn_one(&p, "a15done");
    let (ok, _, err) = p.run(&["worker", "status", "a15done", "done"]);
    assert!(ok, "{err}");

    let (ok, out, err) = p.run(&["worker", "wait", "a15done", "--timeout", "5"]);
    assert!(ok, "a finished wait exits 0: {err}\n{out}");
    assert!(
        out.contains(
            "finished: a15done. pending: none. errors: none. \
             pending_approval: none. statuses: a15done=done"
        ),
        "{out}"
    );
}

/// The deadline with work still running is unfinished work: exit 1, and
/// the report keeps the worker under `pending:` with its live status.
#[test]
fn timed_out_wait_exits_one_and_keeps_the_pending_report() {
    let p = Project::new("a1-wait-timeout");
    write_config(&p.dir);
    spawn_one(&p, "a15slow");

    let (ok, out, err) = p.run(&["worker", "wait", "a15slow", "--timeout", "1"]);
    assert!(!ok, "a timed-out wait must exit non-zero: {err}\n{out}");
    assert!(
        out.contains(
            "finished: none. pending: a15slow. errors: none. \
             pending_approval: none. statuses: a15slow=running"
        ),
        "{out}"
    );
}

/// A wedged pane carries the diagnosis that ends the wait early, under
/// `errors:`, and that early end is a success (exit 0): the reason stays
/// in the text, the worker stays `running`.
#[test]
fn wedged_wait_ends_early_on_the_reason_and_stays_a_success() {
    let p = Project::new("a1-wait-wedged");
    write_config(&p.dir);
    spawn_one(&p, "a15wedged");
    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 \
                {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}}";

    let (ok, out, err) = p.run_env(
        &["worker", "wait", "a15wedged", "--timeout", "10"],
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
    );
    assert!(
        ok,
        "a wedged worker settles the wait as a success: {err}\n{out}"
    );
    assert!(out.contains("errors: a15wedged ("), "{out}");
    assert!(out.contains("deepseek-v4.1-flash-1017"), "{out}");
    assert!(out.contains("a15wedged (error)=running"), "{out}");
    assert!(!out.contains("finished: a15wedged"), "{out}");
}

/// Waiting for the rest of a scope must not return on the worker that was
/// already finished, and an empty rest is a success that says so.
#[test]
fn pending_ignores_the_workers_that_already_finished() {
    let p = Project::new("a1-wait-pending");
    write_config(&p.dir);
    spawn_one(&p, "early");
    spawn_one(&p, "late");
    let (ok, _, err) = p.run(&["worker", "status", "early", "done"]);
    assert!(ok, "{err}");

    let args = ["worker", "wait", "--parent", "", "--pending"];
    let (ok, out, err) = p.run(&[&args[..], &["--timeout", "1"][..]].concat());
    assert!(!ok, "the rest is still running: {err}\n{out}");
    assert!(out.contains("finished: none. pending: late."), "{out}");
    assert!(out.contains(". already finished: early=done"), "{out}");

    let (ok, _, err) = p.run(&["worker", "status", "late", "done"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&args);
    assert!(ok, "{err}");
    assert!(out.contains("nothing left to wait for"), "{out}");
}
