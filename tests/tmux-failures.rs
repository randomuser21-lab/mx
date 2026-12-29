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
        &[
            ("MX_FAKE_CAPTURE_PLAIN_FAIL", "1"),
            ("MX_FAKE_CAPTURE_ALT_FAIL", "1"),
        ],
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

/// A refused `set-option` during session setup fails the spawn and rolls the
/// session back. These options are not cosmetic: `remain-on-exit` and the
/// environment mx passes are what keep a worker's pane and identity alive, so
/// a session that cannot be configured is killed rather than left behind with
/// no record pointing at it.
#[test]
fn a_refused_session_setup_fails_the_spawn_and_leaves_nothing_running() {
    let p = Project::new("tmuxfail-setopt");
    write_config(&p.dir);
    let (ok, out, err) = p.run_env(
        &["worker", "spawn", "--name", "halfmade", "--task", "x"],
        &[("MX_FAKE_SET_OPTION_FAIL", "1")],
    );
    assert!(
        !ok,
        "an unconfigurable session must not read as a started worker: {out}{err}"
    );
    assert!(
        err.contains("cannot configure session options"),
        "the failure is not named: {err}"
    );
    // The session was rolled back and no record survives: nothing to leave an
    // orphan pane behind.
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("halfmade"), "{json}");
    assert!(
        !p.logged().contains("respawn-pane -k"),
        "a session that failed setup was still respawned: {}",
        p.logged()
    );
}

/// A listing whose tmux probe failed is an error, never "no workers yet": the
/// empty answer is a fact about the project, and a broken socket is not.
#[test]
fn a_failed_session_listing_is_not_an_empty_project() {
    let p = Project::new("tmuxfail-listsessions");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, out, err) = p.run_env(&["worker", "list"], &[("MX_FAKE_LIST_SESSIONS_FAIL", "1")]);
    // The listing degrades to the records it has (the session state is derived
    // data), and whatever it prints must not claim the project is empty.
    assert!(
        !out.contains("No workers yet"),
        "a refused probe read as an empty project: {out}{err}"
    );
    assert!(ok || !err.is_empty(), "{ok} {err}");
}

// ---------------------------------------------------------------------------
// The probe branches. A failed probe is the dangerous kind of tmux failure:
// "the session is gone" and "tmux did not answer" are the same empty result to
// a careless caller, and the first one invites a duplicate spawn over a worker
// that is still running. Each test below states which answer mx must give.
// ---------------------------------------------------------------------------

/// A session probe that could not answer must not be read as "the session is
/// gone": the worker would be marked dead, its cursor dropped and a second
/// spawn pointed at the same branch.
#[test]
fn a_failed_session_probe_is_not_a_dead_worker() {
    let p = Project::new("tmuxfail-hassession");
    write_config(&p.dir);
    spawn_one(&p, "target");
    // Baseline: the probe answers and the worker reads as live. Without this
    // line the test passes on a fake tmux that never reaches the branch.
    let (_, base, _) = p.run(&["worker", "list", "--json"]);
    assert!(base.contains("\"status\":\"running\""), "{base}");
    let (ok, out, err) = p.run_env(
        &["worker", "list", "--json"],
        &[("MX_FAKE_HAS_SESSION_FAIL", "1")],
    );
    let text = format!("{out}{err}");
    // Either the probe error is reported, or the record keeps a state that does
    // not claim the worker ended. What must never appear is a verdict the
    // probe could not have made.
    assert!(
        !out.contains("\"status\":\"stopped\"") && !out.contains("\"status\":\"dead\""),
        "an unanswered probe became a verdict: {text}"
    );
    if !ok {
        assert!(
            err.contains("error connecting") || err.contains("has-session"),
            "{err}"
        );
    }
}

/// The same for the pane listing the liveness check uses.
#[test]
fn a_failed_pane_listing_is_not_a_dead_pane() {
    let p = Project::new("tmuxfail-listpanes");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (_, base, _) = p.run(&["worker", "list", "--json"]);
    assert!(base.contains("\"status\":\"running\""), "{base}");
    let (ok, out, err) = p.run_env(
        &["worker", "list", "--json"],
        &[("MX_FAKE_LIST_PANES_FAIL", "1")],
    );
    // The knob has to change the answer, or the branch was never reached.
    assert!(
        !ok || out != base,
        "the failing probe changed nothing, so it was never consulted: {out}"
    );
    assert!(
        !out.contains("\"status\":\"stopped\""),
        "an unanswered pane listing became a verdict: {out}{err}"
    );
    if !ok {
        assert!(err.contains("list-panes"), "{err}");
    }
}

/// A pane that could not be respawned leaves no worker behind: the session was
/// created, so mx has to kill it before reporting the failure.
#[test]
fn a_failed_respawn_rolls_the_session_back() {
    let p = Project::new("tmuxfail-respawn");
    write_config(&p.dir);
    let (ok, out, err) = p.run_env(
        &["worker", "spawn", "--name", "half", "--task", "x"],
        &[("MX_FAKE_RESPAWN_PANE_FAIL", "1")],
    );
    assert!(
        !ok,
        "a pane that never started must not read as a worker: {out}{err}"
    );
    assert!(
        err.contains("respawn") || err.contains("cannot start"),
        "{err}"
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("half"), "{json}");
    assert!(
        p.logged().contains("kill-session"),
        "the unusable session was left running: {}",
        p.logged()
    );
}

/// A multiline payload goes through the paste buffer; a refused paste delivered
/// nothing, so the send must fail rather than report success.
#[test]
fn a_failed_paste_fails_the_send_it_was_carrying() {
    let p = Project::new("tmuxfail-paste");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, out, err) = p.run_env(
        &["worker", "send", "target", "line one\nline two"],
        &[("MX_FAKE_PASTE_BUFFER_FAIL", "1")],
    );
    assert!(!ok, "a refused paste delivered nothing: {out}{err}");
    assert!(err.contains("paste-buffer"), "{err}");
}

/// The paste buffer is deleted after use. That cleanup failing is harmless: the
/// buffer is transient and the text is already in the pane, so the send stands.
#[test]
fn a_refused_buffer_cleanup_does_not_undo_the_send() {
    let p = Project::new("tmuxfail-delbuffer");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, _out, err) = p.run_env(
        &["worker", "send", "target", "line one\nline two"],
        &[("MX_FAKE_DELETE_BUFFER_FAIL", "1")],
    );
    assert!(
        ok,
        "the send landed; the cleanup is not its business: {err}"
    );
    assert!(
        p.logged().contains("paste-buffer"),
        "the send never pasted: {}",
        p.logged()
    );
}

/// Inside the worker's own tmux server, `open` switches the current client
/// instead of attaching. A refused switch leaves the human where they were, so it must be an error.
#[test]
fn a_refused_switch_is_an_error_not_a_silent_stay() {
    let p = Project::new("tmuxfail-switch");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, out, err) = p.run_env(
        &["worker", "open", "target"],
        &[
            ("MX_FAKE_SWITCH_CLIENT_FAIL", "1"),
            ("TMUX_TMPDIR", ""),
            ("TMUX", &client_of(&p, "target")),
        ],
    );
    assert!(!ok, "a refused switch must not read as entered: {out}{err}");
    assert!(err.contains("switch-client failed"), "{err}");
    assert!(
        !p.logged().contains("attach-session"),
        "it attached in a terminal that is already inside tmux: {}",
        p.logged()
    );
}

/// The session-name probe (`display-message -p '#S'`) is how an orchestrator
/// shell inside tmux learns who its session is. It is best effort by design:
/// a tmux that will not answer must leave the identity heuristic on its next
/// fallback, not fail the spawn of the worker being started.
#[test]
fn a_refused_session_name_probe_does_not_break_the_spawn() {
    let p = Project::new("tmuxfail-displaymsg");
    write_config(&p.dir);
    let (ok, out, err) = p.run_env(
        &["worker", "spawn", "--name", "probeless", "--task", "x"],
        &[
            ("MX_FAKE_DISPLAY_MESSAGE_FAIL", "1"),
            ("TMUX", "/tmp/fake,1,0"),
        ],
    );
    assert!(ok, "a probe is not the spawn: {out}{err}");
    assert!(
        p.logged().contains("display-message"),
        "the probe never ran, so the knob proves nothing: {}",
        p.logged()
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("probeless"), "{json}");
    assert_json_wellformed("worker list --json", &json);
}

/// A refused `set-environment` is part of the same setup call as
/// `remain-on-exit`: the session cannot be trusted to carry mx's identity
/// (a worker that cannot see `MX_AGENT` cannot report, resolve a parent or
/// write to its own inbox), so it is rolled back and the spawn fails.
#[test]
fn a_refused_environment_fails_the_spawn_and_leaves_nothing_running() {
    let p = Project::new("tmuxfail-setenv");
    write_config(&p.dir);
    let (ok, out, err) = p.run_env(
        &["worker", "spawn", "--name", "anonymous", "--task", "x"],
        &[("MX_FAKE_SET_ENVIRONMENT_FAIL", "1")],
    );
    assert!(
        !ok,
        "a session without mx's identity must not start: {out}{err}"
    );
    assert!(err.contains("cannot configure session options"), "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("anonymous"), "{json}");
    assert!(p.logged().contains("kill-session"), "{}", p.logged());
}

/// The return-key binding is a convenience layered on a working worker: a
/// refused `bind-key` is a warning, and the spawn stands.
#[test]
fn a_refused_binding_warns_and_the_worker_starts() {
    let p = Project::new("tmuxfail-bindkey");
    write_config(&p.dir);
    // The binding only exists when a return key is configured, so the fixture
    // has to ask for one: `return_key = ""` (the default) means the branch is
    // never reached and a green test would prove nothing.
    let config = state_dir(&p.dir).join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        text.replace(
            "status_hint = false",
            "status_hint = false\nreturn_key = \"C-o\"\norchestrator_session = \"work\"",
        ),
    )
    .unwrap();
    let (ok, out, err) = p.run_env(
        &["worker", "spawn", "--name", "unbound", "--task", "x"],
        &[("MX_FAKE_BIND_KEY_FAIL", "1")],
    );
    assert!(
        ok,
        "a refused binding must not fail a spawn: out={out} err={err}"
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("unbound"), "{json}");
    // The binding was attempted (the other half of the contract: mx does not
    // skip it silently).
    assert!(p.logged().contains("bind-key"), "{}", p.logged());
}
