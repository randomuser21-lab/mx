//! The user-facing text of a failed tmux call.
//!
//! The fake tmux models a failure for most of the verbs mx runs (`SEND_KEYS`,
//! `KILL_SESSION`, `NEW_SESSION`, `CAPTURE_PANE`, …) and 19 of those knobs were
//! never set by a test: the error text a user sees when a send or a kill fails
//! was unguarded. These are the two a caller acts on.

mod common;

use common::*;

/// A send that tmux refused must not read as delivered: the message says what
/// failed, and the exit code is non-zero.
#[test]
fn a_failed_send_is_reported_not_swallowed() {
    let p = Project::new("tmuxfail-send");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, out, err) = p.run_env(
        &["worker", "send", "target", "hello"],
        &[("MX_FAKE_SEND_KEYS_FAIL", "1")],
    );
    assert!(!ok, "a refused send must fail: {out}{err}");
    assert!(
        err.contains("send-keys failed") || err.contains("cannot send"),
        "the failure is not named: {err}"
    );
}

/// A kill whose `kill-session` was refused must not report the worker killed:
/// the record has to match what tmux did, or the next spawn fights a live
/// session it believes is gone.
#[test]
fn a_failed_kill_is_reported_not_swallowed() {
    let p = Project::new("tmuxfail-kill");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, _out, err) = p.run_env(
        &["worker", "kill", "target"],
        &[("MX_FAKE_KILL_SESSION_FAIL", "1")],
    );
    assert!(!ok, "a refused kill must fail: {err}");
    assert!(err.contains("kill-session failed"), "{err}");
    // The record is still there and still says the session is live.
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"target\""), "{json}");
}

/// A capture that tmux refused says so instead of printing an empty pane: an
/// empty capture is indistinguishable from a worker that has not painted yet.
#[test]
fn a_failed_capture_is_reported_not_rendered_as_empty() {
    let p = Project::new("tmuxfail-capture");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, out, err) = p.run_env(
        &["worker", "capture", "target"],
        &[("MX_FAKE_CAPTURE_PLAIN_FAIL", "1"), ("MX_FAKE_CAPTURE_ALT_FAIL", "1")],
    );
    assert!(!ok, "a refused capture must fail: {out}{err}");
    assert!(err.contains("capture-pane failed"), "{err}");
}

/// A restart whose `new-session` was refused leaves the worker alone and says
/// why: a silent success would leave the record claiming a session that does
/// not exist.
#[test]
fn a_failed_restart_keeps_the_worker_and_names_the_failure() {
    let p = Project::new("tmuxfail-restart");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, out, err) = p.run_env(
        &["worker", "restart", "target"],
        &[("MX_FAKE_NEW_SESSION_FAIL", "1")],
    );
    assert!(!ok, "a refused restart must fail: {out}{err}");
    assert!(
        err.contains("new-session failed") || err.contains("cannot start"),
        "the failure is not named: {err}"
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"target\""), "{json}");
}
