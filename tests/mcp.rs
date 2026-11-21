mod common;

use std::fs;
use common::*;
#[test]
fn mcp_spawn_records_the_calling_worker_as_parent() {
    let p = Project::new("mcp-tree");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "x"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"grand\",\"task\":\"x\"}}}\n"
    );
    let (ok, out, err) = p.run_stdin(
        &["mcp", "--self", "child", "--parent", "lead"],
        request,
        &[],
    );
    assert!(ok, "{err}\n{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    let grand = json
        .split("{\"name\":\"grand\"")
        .nth(1)
        .unwrap_or_else(|| panic!("grand missing: {json}"))
        .split('}')
        .next()
        .unwrap();
    assert!(grand.contains("\"parent\":\"child\""), "{grand}");
    assert!(grand.contains("\"depth\":2"), "{grand}");
}

/// Restoring must keep a root worker at the root. Passing its saved empty
/// parent must not fall back to the environment identity of the restorer,
/// which previously turned lead/child into a two-node cycle.
#[test]
fn mcp_wiring_pins_the_worker_tmux_socket() {
    let p = Project::new("mcp-socket");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "sock", "--task", "x"]);
    assert!(ok, "{err}");
    let mcp_dir = p.dir.join(".multiplexeur/mcp");
    let file = fs::read_dir(&mcp_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .expect("claude mcp config");
    let text = fs::read_to_string(file).unwrap();
    assert!(text.contains("\"--socket\""), "{text}");

    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "sock-codex",
        "--harness",
        "codex",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let log = p.logged();
    assert!(
        log.contains("--socket"),
        "codex wiring lacks the socket:\n{log}"
    );
}

/// Lifecycle verbs must follow the socket stored on the worker, not the socket
/// the current command resolved. A pre-migration record has an empty socket
/// (the shared default server); a test record uses `legacy`.
#[test]
fn lifecycle_commands_target_the_recorded_socket() {
    let p = Project::new("record-socket");
    write_config(&p.dir);
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "old", "--task", "x"],
        &[("MX_TMUX_SOCKET", "legacy")],
    );
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"socket\":\"legacy\""), "{json}");

    fs::write(p.dir.join("sockets"), "").unwrap();
    let (ok, _, err) = p.run(&["worker", "restart", "old"]);
    assert!(ok, "{err}");
    let sockets = p.socket_log();
    assert!(!sockets.trim().is_empty(), "restart never called tmux");
    assert!(
        sockets.lines().all(|s| s == "legacy"),
        "restart used the wrong socket: {sockets}"
    );

    fs::write(p.dir.join("sockets"), "").unwrap();
    let (ok, _, err) = p.run(&["worker", "kill", "old"]);
    assert!(ok, "{err}");
    let sockets = p.socket_log();
    assert!(!sockets.trim().is_empty(), "kill never called tmux");
    assert!(
        sockets.lines().all(|s| s == "legacy"),
        "kill used the wrong socket: {sockets}"
    );
}

/// A tmux transport failure is not proof that the session is gone. Marking the
/// record killed made the lie permanent because refresh preserves `killed`.
#[test]
fn kill_reports_a_tmux_failure_instead_of_marking_the_worker_killed() {
    let p = Project::new("kill-tmux-fail");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alive", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(&["worker", "kill", "alive"], &[("MX_FAKE_TMUX_FAIL", "1")]);
    assert!(!ok, "kill hid the tmux failure");
    assert!(err.contains("cannot check tmux session"), "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"running\""), "{json}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(sessions.contains("mx-alive"), "{sessions}");
}
