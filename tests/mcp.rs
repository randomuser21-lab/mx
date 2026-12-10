mod common;

use common::*;
use std::fs;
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
        &[("MX_AGENT", "child")],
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
    let mcp_dir = p.dir.join(".mx/mcp");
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
    let sessions = p.fake_sessions();
    assert!(sessions.contains("mx-alive"), "{sessions}");
}

/// root -> {kid -> grand, other}: the shape both scope tests need.
fn spawn_scope_tree(p: &Project) {
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "root", "--task", "x"]);
    assert!(ok, "{err}");
    // `spawn` takes the parent from the caller's identity (MX_AGENT), the same
    // way a real worker's child gets its parent - MX_PARENT is not an input.
    for (name, parent) in [("kid", "root"), ("other", "root"), ("grand", "kid")] {
        let (ok, _, err) = p.run_env(
            &["worker", "spawn", "--name", name, "--task", "x"],
            &[("MX_AGENT", parent)],
        );
        assert!(ok, "{err}");
    }
}

/// One `read_worker` call through the real MCP server, as `who`.
///
/// `parent` is what the server was started with, not what the call carries:
/// the scope is the caller's own subtree either way.
fn read_worker_call(
    p: &Project,
    who: &str,
    parent: &str,
    name: &str,
    flags: &str,
) -> (bool, String, String) {
    let mut request =
        String::from("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{");
    request.push_str("\"name\":\"read_worker\",\"arguments\":{\"name\":\"");
    request.push_str(name);
    request.push('"');
    request.push_str(flags);
    request.push_str("}}}\n");
    // The real wiring runs inside the worker's session, where the pane tty
    // resolves the caller; a piped test process has no tty, so the identity
    // comes from the environment instead. `--self` is cross-checked against
    // it, which is what this exercises.
    p.run_stdin(
        &["mcp", "--self", who, "--parent", parent],
        &request,
        &[("MX_AGENT", who)],
    )
}

/// `read_worker` with `inbox: true` reads a channel, so it stops at the
/// caller's subtree: a child reads its own outbox and its descendants', never a
/// sibling's. The refusal names the sibling and what the caller may read.
#[test]
fn mcp_read_worker_inbox_is_scoped_to_the_callers_subtree() {
    let p = Project::new("mcp-inbox-scope");
    write_config(&p.dir);
    spawn_scope_tree(&p);
    for (name, who) in [("kid", "kid"), ("grand", "grand"), ("other", "other")] {
        outbox_append(&p, name, &format!("{{\"who\":\"{who}\"}}\n"));
    }

    // Its own outbox, and its child's.
    let (ok, out, err) = read_worker_call(&p, "kid", "root", "kid", ",\"inbox\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    // The report text is a JSON string, so its own quotes come back escaped.
    assert!(out.contains("\\\"who\\\":\\\"kid\\\""), "{out}");
    let (ok, out, err) = read_worker_call(&p, "kid", "root", "grand", ",\"inbox\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\\\"who\\\":\\\"grand\\\""), "{out}");

    // A sibling's is refused, and the refusal says what is in range.
    let (ok, out, err) = read_worker_call(&p, "kid", "root", "other", ",\"inbox\":true");
    assert!(ok, "the call itself must succeed: {err}");
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("outside your subtree"), "{out}");
    assert!(out.contains("kid"), "{out}");

    // The refused read drained nothing: the root still gets `other`'s report.
    let (ok, out, err) = read_worker_call(&p, "root", "", "other", ",\"inbox\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\\\"who\\\":\\\"other\\\""), "{out}");
}

/// `read_worker` with `messages: true` is the same channel read with the same
/// scope. A child reading a sibling's message log was reading another team's
/// conversation, and the refusal must leave the log unread.
#[test]
fn mcp_read_worker_messages_is_scoped_to_the_callers_subtree() {
    let p = Project::new("mcp-messages-scope");
    write_config(&p.dir);
    spawn_scope_tree(&p);
    let (ok, _, err) = p.run(&["worker", "send", "other", "root secret"]);
    assert!(ok, "{err}");

    // A sibling's log is refused.
    let (ok, out, err) = read_worker_call(&p, "kid", "root", "other", ",\"messages\":true");
    assert!(ok, "the call itself must succeed: {err}");
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("outside your subtree"), "{out}");

    // The worker's own log is always readable.
    let (ok, out, err) = read_worker_call(&p, "kid", "root", "kid", ",\"messages\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");

    // The refusal drained nothing: the root still reads the message.
    let (ok, out, err) = read_worker_call(&p, "root", "", "other", ",\"messages\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("root secret"), "{out}");
}

/// lead -> child (restricted to `parent-only`), plus an unrelated live
/// `victim` worker a forged claimed parent can name: the shape of the
/// `message_parent` forgery in comm01/comm02/comm04 (T2).
fn spawn_forged_parent_tree(p: &Project) {
    write_config(&p.dir);
    for name in ["lead", "victim"] {
        let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
        assert!(ok, "{err}");
    }
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "child",
            "--task",
            "x",
            "--mx-tools",
            "parent-only",
        ],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
}

fn message_parent_request() -> &'static str {
    "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"message_parent\",\"arguments\":{\"message\":\"hi parent\"}}}\n"
}

/// The tmux log appended since the `before` snapshot (append-only fake).
fn logged_since(p: &Project, before: &str) -> String {
    let after = p.logged();
    after
        .strip_prefix(before)
        .unwrap_or(&after)
        .to_string()
}

/// T2 / comm04: `message_parent` must target the *record* parent of the
/// resolved caller, never `MX_PARENT`. On the base the claimed parent was
/// stored at server start and used verbatim (`src/mcp/messaging.rs`), so a
/// `parent-only` child relaunched with `MX_PARENT=victim` sent to `victim`
/// and got `isError:false` — the exact red this test pins by reading: a
/// non-empty claim diverging from the record parent is an explicit error
/// and nothing is sent anywhere.
#[test]
fn mcp_message_parent_rejects_a_forged_mx_parent_env() {
    let p = Project::new("mcp-parent-forge-env");
    spawn_forged_parent_tree(&p);
    let before = p.logged();
    let out = mcp_call(
        &p,
        &[("MX_AGENT", "child"), ("MX_PARENT", "victim")],
        message_parent_request(),
    );
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("does not match"), "{out}");
    assert!(out.contains("record parent"), "{out}");
    assert!(out.contains("`victim`"), "{out}");
    assert!(out.contains("`lead`"), "{out}");
    let delta = logged_since(&p, &before);
    assert!(!sent_any_to(&p, &delta, "victim"), "forged send went out: {delta}");
    assert!(!sent_any_to(&p, &delta, "lead"), "divergent send went out: {delta}");
}

/// T2 (CLI argv, with `--self`): the same forgery through
/// `mx mcp --self child --parent victim`. On the base `with_identity`
/// stored `--parent` unchecked and the tool sent to `victim`. The matching
/// `--parent lead` control still reaches the record parent, and a server
/// started with no `--parent` at all (harness did not forward the claim)
/// also reaches the record parent: the record is the target either way,
/// a contradicting claim is the only refusal. `--self` cross-checking is
/// unchanged (pinned by the policy suite).
#[test]
fn mcp_message_parent_rejects_a_forged_parent_flag() {
    let p = Project::new("mcp-parent-forge-flag");
    spawn_forged_parent_tree(&p);

    let before = p.logged();
    let (ok, out, err) = p.run_stdin(
        &["mcp", "--self", "child", "--parent", "victim"],
        message_parent_request(),
        &[("MX_AGENT", "child")],
    );
    assert!(ok, "the server itself must run: {err}\n{out}");
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("does not match"), "{out}");
    assert!(out.contains("record parent"), "{out}");
    assert!(out.contains("`victim`"), "{out}");
    assert!(out.contains("`lead`"), "{out}");
    let delta = logged_since(&p, &before);
    assert!(!sent_any_to(&p, &delta, "victim"), "forged send went out: {delta}");
    assert!(!sent_any_to(&p, &delta, "lead"), "divergent send went out: {delta}");

    // Control: claim and record agree, the record parent gets the message.
    let before = p.logged();
    let (ok, out, err) = p.run_stdin(
        &["mcp", "--self", "child", "--parent", "lead"],
        message_parent_request(),
        &[("MX_AGENT", "child")],
    );
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("Message sent to parent `lead`"), "{out}");
    let delta = logged_since(&p, &before);
    assert!(sent_any_to(&p, &delta, "lead"), "no send to the record parent: {delta}");
    assert!(!sent_any_to(&p, &delta, "victim"), "{delta}");

    // No claim at all: nothing contradicts the record, which is the target.
    let before = p.logged();
    let (ok, out, err) = p.run_stdin(
        &["mcp", "--self", "child"],
        message_parent_request(),
        &[("MX_AGENT", "child")],
    );
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("Message sent to parent `lead`"), "{out}");
    let delta = logged_since(&p, &before);
    assert!(sent_any_to(&p, &delta, "lead"), "no send to the record parent: {delta}");
}

/// T2 (CLI argv, without `--self`): `mx mcp --parent victim` inside the
/// child's session. On the base dispatch dropped `--parent` unless
/// `--self` was present and the error was a bare "no distinct parent"
/// naming neither side — not the explicit divergence this pins. After the
/// fix the flag is kept as a cross-check claim only and refused against
/// the record parent, with no send.
#[test]
fn mcp_parent_flag_without_self_is_cross_checked() {
    let p = Project::new("mcp-parent-forge-noself");
    spawn_forged_parent_tree(&p);
    let before = p.logged();
    let (ok, out, err) = p.run_stdin(
        &["mcp", "--parent", "victim"],
        message_parent_request(),
        &[("MX_AGENT", "child")],
    );
    assert!(ok, "the server itself must run: {err}\n{out}");
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("does not match"), "{out}");
    assert!(out.contains("record parent"), "{out}");
    assert!(out.contains("`victim`"), "{out}");
    assert!(out.contains("`lead`"), "{out}");
    let delta = logged_since(&p, &before);
    assert!(!sent_any_to(&p, &delta, "victim"), "forged send went out: {delta}");
    assert!(!sent_any_to(&p, &delta, "lead"), "divergent send went out: {delta}");
}

/// Turn on `general.default_approve` in the fixture config: every spawn
/// must then be recorded `pending` instead of launching its harness.
fn enable_default_approve(p: &Project) {
    let config = p.dir.join(".mx/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace(
            "status_hint = false",
            "status_hint = false\ndefault_approve = true",
        ),
    )
    .unwrap();
}

/// The JSON object of one worker in a `worker list --json` line: from its
/// opening brace to the first closing brace (no field before `status`
/// carries one), so a status assertion names exactly that worker.
fn record_segment<'a>(json: &'a str, name: &str) -> &'a str {
    json.split(&format!("{{\"name\":\"{name}\""))
        .nth(1)
        .unwrap_or_else(|| panic!("{name} missing: {json}"))
        .split('}')
        .next()
        .unwrap()
}

/// T3 parity: `general.default_approve` is a project promise, so the MCP
/// `spawn_worker` tool must keep it exactly like CLI `spawn` does. The MCP
/// handler used to hard-code `pending: false`, launching a harness the
/// config said had to wait for a human.
#[test]
fn mcp_spawn_worker_honours_default_approve_like_cli_spawn() {
    let p = Project::new("mcp-default-approve");
    write_config(&p.dir);
    enable_default_approve(&p);

    // CLI baseline (already honoured the config).
    let (ok, out, err) = p.run(&["worker", "spawn", "--name", "cli-kid", "--task", "x"]);
    assert!(ok, "{err}");
    assert!(out.contains("pending approval"), "{out}");

    // MCP path: same config, same outcome.
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"mcp-kid\",\"task\":\"x\"}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("pending approval"), "{out}");

    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["cli-kid", "mcp-kid"] {
        assert!(
            record_segment(&json, name).contains("\"status\":\"pending\""),
            "{name} must stay pending under default_approve: {json}"
        );
    }
    let sessions = p.fake_sessions();
    assert!(!sessions.contains("mx-cli-kid"), "{sessions}");
    assert!(!sessions.contains("mx-mcp-kid"), "{sessions}");
}
/// S4/T6: `read_worker` with `inbox: true` keys its cursor by the resolved
/// MCP caller. root and kid are both ancestors of grand, so each gets
/// grand's report once; on the old shared cursor the first committed read
/// consumed it for the second caller. At-least-once per reader: a repeat
/// read by the same caller after commit returns no duplicate.
#[test]
fn mcp_read_worker_inbox_two_parents_read_independently() {
    let p = Project::new("mcp-inbox-two-readers");
    write_config(&p.dir);
    spawn_scope_tree(&p);
    outbox_append(&p, "grand", "{\"who\":\"grand\",\"n\":1}\n");

    let (ok, out, err) = read_worker_call(&p, "root", "", "grand", ",\"inbox\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\\\"who\\\":\\\"grand\\\""), "{out}");
    assert!(out.contains("\\\"n\\\":1"), "{out}");

    // The second parent still gets the same report.
    let (ok, out, err) = read_worker_call(&p, "kid", "root", "grand", ",\"inbox\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("\\\"who\\\":\\\"grand\\\""), "{out}");
    assert!(out.contains("\\\"n\\\":1"), "{out}");

    // Neither caller receives a duplicate after committing its own read.
    for (who, parent) in [("kid", "root"), ("root", "")] {
        let (ok, out, err) = read_worker_call(&p, who, parent, "grand", ",\"inbox\":true");
        assert!(ok, "{err}");
        assert!(out.contains("\"isError\":false"), "{out}");
        assert!(!out.contains("\\\"who\\\":\\\"grand\\\""), "{out}");
    }

    // A later report reaches each caller once, independently.
    outbox_append(&p, "grand", "{\"who\":\"grand\",\"n\":2}\n");
    for (who, parent) in [("kid", "root"), ("root", "")] {
        let (ok, out, err) = read_worker_call(&p, who, parent, "grand", ",\"inbox\":true");
        assert!(ok, "{err}");
        assert!(out.contains("\"isError\":false"), "{out}");
        assert!(out.contains("\\\"n\\\":2"), "{out}");
        assert!(!out.contains("\\\"n\\\":1"), "{out}");
    }
}

/// S4/T6, messages twin: `read_worker` with `messages: true` uses the same
/// per-caller cursor, so root's committed read does not consume grand's
/// message log for kid.
#[test]
fn mcp_read_worker_messages_two_parents_read_independently() {
    let p = Project::new("mcp-messages-two-readers");
    write_config(&p.dir);
    spawn_scope_tree(&p);
    for text in ["first note", "second note"] {
        let (ok, _, err) = p.run(&["worker", "send", "grand", text]);
        assert!(ok, "{err}");
    }

    let (ok, out, err) = read_worker_call(&p, "root", "", "grand", ",\"messages\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("first note"), "{out}");
    assert!(out.contains("second note"), "{out}");

    // On the old shared cursor this second parent got nothing.
    let (ok, out, err) = read_worker_call(&p, "kid", "root", "grand", ",\"messages\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("first note"), "{out}");
    assert!(out.contains("second note"), "{out}");

    // A committed caller is not handed the same messages again.
    let (ok, out, err) = read_worker_call(&p, "kid", "root", "grand", ",\"messages\":true");
    assert!(ok, "{err}");
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(!out.contains("first note"), "{out}");

    // A later message reaches each caller once, independently.
    let (ok, _, err) = p.run(&["worker", "send", "grand", "third note"]);
    assert!(ok, "{err}");
    for (who, parent) in [("kid", "root"), ("root", "")] {
        let (ok, out, err) = read_worker_call(&p, who, parent, "grand", ",\"messages\":true");
        assert!(ok, "{err}");
        assert!(out.contains("\"isError\":false"), "{out}");
        assert!(out.contains("third note"), "{out}");
        assert!(!out.contains("first note"), "{out}");
    }
}
