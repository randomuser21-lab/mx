//! The attach path: `worker open`, `back` and `spawn --open`.
//!
//! Six spellings of one command reach one `tmux attach-session` inside an
//! interactive terminal, and this was the only slice of the CLI with no
//! behavioural test at all: the fake tmux models an attach failure and nothing
//! ever set it. What is pinned here is the contract a caller can rely on — the
//! attach happens, a failed attach is an error rather than a silent success,
//! and `--print` answers without a terminal.

mod common;

use common::*;
use std::fs;

/// A live worker's `open` reaches tmux, addressed to its session.
#[test]
fn open_attaches_to_the_workers_session() {
    let p = Project::new("attach-open");
    write_config(&p.dir);
    spawn_one(&p, "target");

    let (ok, out, err) = p.run(&["worker", "open", "target"]);
    assert!(ok, "{err}\n{out}");
    let log = p.logged();
    assert!(
        log.contains("attach-session") && log.contains("mx-target"),
        "no attach was attempted: {log}"
    );
}

/// A failing attach is reported, not swallowed: the pane never opened, and a
/// caller that exits 0 would have it believe the human is looking at it.
#[test]
fn a_failed_attach_is_an_error() {
    let p = Project::new("attach-fail");
    write_config(&p.dir);
    spawn_one(&p, "target");

    let (ok, _, err) = p.run_env(
        &["worker", "open", "target"],
        &[("MX_FAKE_ATTACH_SESSION_FAIL", "1")],
    );
    assert!(!ok, "a refused attach must not read as success");
    assert!(err.contains("attach-session failed"), "{err}");
}

/// `--print` is the answer for a caller with no terminal: the record already
/// carries the session and the socket, so nothing has to be attached.
#[test]
fn print_answers_without_attaching() {
    let p = Project::new("attach-print");
    write_config(&p.dir);
    spawn_one(&p, "target");

    let (ok, out, err) = p.run_env(
        &["worker", "open", "target", "--print"],
        &[("MX_FAKE_ATTACH_SESSION_FAIL", "1")],
    );
    assert!(ok, "{err}");
    assert!(out.contains("mx-target"), "{out}");
    assert!(
        !p.logged().contains("attach-session"),
        "--print must not attach"
    );
}

/// `mx back` attaches to the named session, and refuses the same failure.
#[test]
fn back_attaches_and_reports_a_failure() {
    let p = Project::new("attach-back");
    write_config(&p.dir);
    // `back` refuses a session that is not running, so the fixture has to have
    // one: the fake tmux answers from its session list.
    p.set_fake_sessions("main\n");
    let (ok, _, err) = p.run(&["back", "main"]);
    assert!(ok, "{err}");
    assert!(p.logged().contains("attach-session"), "{}", p.logged());

    let (ok, _, err) = p.run_env(&["back", "main"], &[("MX_FAKE_ATTACH_SESSION_FAIL", "1")]);
    assert!(!ok);
    assert!(err.contains("attach-session failed"), "{err}");
}

/// `switch-client` only works on the server that holds the terminal. From the
/// user's own tmux it failed with "no current client", or moved whoever was
/// attached to the project (P1-01).
#[test]
fn open_attaches_from_another_tmux_server_and_switches_on_its_own() {
    let p = Project::new("attach-server");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let own = client_of(&p, "target");
    for (client, switches) in [("/tmp/tmux-1/default,1,0", false), (own.as_str(), true)] {
        fs::remove_file(&p.logs).unwrap();
        let env = [("TMUX_TMPDIR", ""), ("TMUX", client)];
        let (ok, _, err) = p.run_env(&["worker", "open", "target"], &env);
        assert!(ok, "{err}");
        let log = p.logged();
        assert_eq!(log.contains("switch-client"), switches, "{client}: {log}");
        assert_eq!(log.contains("attach-session"), !switches, "{client}: {log}");
    }
}

/// The orchestrator is the user's own session, on the user's own server.
#[test]
fn back_finds_an_orchestrator_on_the_users_server() {
    let p = Project::new("attach-back-default");
    write_config(&p.dir);
    fs::write(p.dir.join("sessions"), "main\n").unwrap();
    let (ok, _, err) = p.run(&["back", "main"]);
    assert!(ok, "{err}");
    assert!(
        p.timeline().contains("tmux -L default attach-session"),
        "{}",
        p.timeline()
    );
}

/// `spawn --open` starts the worker and enters it in one command.
#[test]
fn spawn_open_attaches_after_starting() {
    let p = Project::new("attach-spawn-open");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&[
        "worker", "spawn", "--name", "opened", "--task", "x", "--open",
    ]);
    assert!(ok, "{err}\n{out}");
    let log = p.logged();
    assert!(
        log.contains("new-session") && log.contains("attach-session"),
        "spawn --open did not attach: {log}"
    );
}
