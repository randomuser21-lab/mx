mod common;

use common::*;
use std::fs;
#[test]
fn messages_verb_reads_the_log_and_honours_the_cursor() {
    let p = Project::new("messages-verb");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");

    // Nothing was ever sent: an empty read, not an error.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert!(out.contains("\"cursor\":null"), "{out}");

    // A send lands. Its record names from (empty: the orchestrator's CLI),
    // to and the text.
    let (ok, _, err) = p.run(&["worker", "send", "kid", "hello there"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"kind\":\"message\""), "{out}");
    assert!(out.contains("\"from\":\"\""), "{out}");
    assert!(out.contains("\"to\":\"kid\""), "{out}");
    assert!(out.contains("hello there"), "{out}");
    let cursor = out
        .split("\"cursor\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("a cursor came back");

    // A plain read consumed it.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("\"lines\":[]"),
        "cursor did not advance: {out}"
    );

    // One more message lands; the stored cursor still sits before it.
    let (ok, _, err) = p.run(&["worker", "send", "kid", "second note"]);
    assert!(ok, "{err}");
    // --since replays everything after the first cursor without moving the
    // stored position, so the consuming read after it still owns the new
    // message.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json", "--since", cursor]);
    assert!(ok, "{err}");
    assert!(out.contains("second note"), "{out}");
    assert!(
        !out.contains("hello there"),
        "the replay began after line 1: {out}"
    );
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("second note"),
        "the replay disturbed the stored cursor: {out}"
    );
    // And now it is consumed.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}

#[test]
fn a_failed_send_writes_nothing_to_the_message_log() {
    let p = Project::new("messages-failed");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "live", "--task", "x"]);
    assert!(ok, "{err}");
    // A send to a worker that never existed fails, and writes nothing.
    let (ok, _, _) = p.run(&["worker", "send", "ghost", "hello"]);
    assert!(!ok);
    let (ok, out, err) = p.run(&["worker", "messages", "live", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}
#[test]
fn broadcast_verb_reaches_live_members_of_an_objective() {
    let p = Project::new("broadcast-verb");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "sweep", "Goal"]);
    assert!(ok, "{err}");
    for name in ["alpha", "beta", "gamma"] {
        let (ok, _, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            name,
            "--objective",
            "sweep",
            "--task",
            "x",
        ]);
        assert!(ok, "{err}");
    }
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "outsider", "--task", "x"]);
    assert!(ok, "{err}");

    let (ok, out, err) = p.run(&["worker", "broadcast", "--objective", "sweep", "fall in"]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: alpha, beta, gamma"), "{out}");
    assert!(out.contains("Failed: none"), "{out}");
    let log = p.logged();
    for name in ["alpha", "beta", "gamma"] {
        assert!(
            log.contains(&format!("send-keys -t =mx-{name}: -l -- 'fall in'")),
            "{name} did not get the text: {log}"
        );
    }
    assert!(!sent_any(p.logged().as_str(), "outsider"), "{log}");

    // A scope that matches nothing is an error, not a quiet success.
    let (ok, _, err) = p.run(&["worker", "broadcast", "--objective", "nope", "hi"]);
    assert!(!ok, "an empty scope must not exit 0");
    assert!(err.contains("no worker matches"), "{err}");
    assert!(err.contains("nope"), "{err}");

    // Neither selector is an argument error.
    let (ok, _, err) = p.run(&["worker", "broadcast", "hi"]);
    assert!(!ok);
    assert!(
        err.contains("--objective"),
        "the CLI phrasing names the flags: {err}"
    );
}

#[test]
fn a_broadcast_excludes_the_caller_and_rejects_a_dead_scope() {
    let p = Project::new("broadcast-dead");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "spawn", "--name", "kid", "--task", "y"], &lead);
    assert!(ok, "{err}");

    // A team leader addressing its own team does not message itself.
    let env = [("MX_AGENT", "lead"), ("MX_PARENT", "orchestrator")];
    let (ok, out, err) = p.run_env(&["worker", "broadcast", "--parent", "lead", "go"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: kid"), "{out}");
    let logged = p.logged();
    let sent: Vec<&str> = logged
        .lines()
        .filter(|l| l.starts_with("send-keys"))
        .collect();
    assert!(
        sent.iter().all(|l| !l.contains("=mx-lead:")),
        "the caller was messaged: {sent:?}"
    );
    assert!(sent.iter().any(|l| l.contains("=mx-kid:")), "{sent:?}");

    // A scope with one dead member delivers to the living and reports
    // the dead one as failed, never silently skipping it.
    let lead_still = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "bud", "--task", "z"],
        &lead_still,
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "kill", "kid"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "broadcast", "--parent", "lead", "go"]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: bud"), "{out}");
    assert!(out.contains("kid: not running"), "{out}");

    // The dead-member case: a scope whose every member is dead matches
    // nothing, and an error says so instead of reporting a quiet success.
    let (ok, _, err) = p.run(&["worker", "kill", "bud"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "broadcast", "--parent", "lead", "go"]);
    assert!(!ok, "an all-dead scope must not exit 0: {out} {err}");
    assert!(err.contains("no worker matches"), "{err}");

    // The message log still records what landed while kid was alive: the
    // kill closed the session, not the conversation.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("go"), "{out}");
}

#[test]
fn message_objective_tool_is_listed_gated_and_dispatched() {
    let p = Project::new("objective-tool");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "sweep", "Goal"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "member",
        "--objective",
        "sweep",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "member")];

    // The full inventory lists the new tool.
    let listed = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
    );
    assert!(listed.contains("message_objective"), "{listed}");

    // Dispatch from the orchestrator: a live worker of the objective
    // gets the message.
    let call = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"message_objective\",\"arguments\":{\"message\":\"hold\",\"objective\":\"sweep\"}}}\n";
    let out = mcp_call(&p, &[], call);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("Delivered to: member"), "{out}");
    // The caller itself is never a target: called by member, member is
    // the only worker of the objective, so the scope matches nothing.
    let out = mcp_call(
        &p,
        &[("MX_AGENT", "member")],
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"message_objective\",\"arguments\":{\"message\":\"hold\",\"objective\":\"sweep\"}}}\n",
    );
    assert!(
        out.contains("\"isError\":true"),
        "self-messaging must fail: {out}"
    );
    assert!(out.contains("no worker matches"), "{out}");
    let _ = env;

    // No selector is an argument error.
    let out = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"message_objective\",\"arguments\":{\"message\":\"x\"}}}\n",
    );
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("one of"), "{out}");
}

#[test]
fn a_broadcast_overlaps_its_sends_instead_of_serialising_the_gaps() {
    let p = Project::new("broadcast-overlap");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "team", "Goal"]);
    assert!(ok, "{err}");
    for name in ["one", "two", "three"] {
        let (ok, _, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            name,
            "--objective",
            "team",
            "--task",
            "x",
        ]);
        assert!(ok, "{err}");
    }

    let (ok, out, err) = p.run(&["worker", "broadcast", "--objective", "team", "sync now"]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: one, three, two"), "{out}");

    // The proof is ordering, not timing: every text send is stamped before
    // the first Enter, which can only happen when the three 100 ms gaps
    // run concurrently. Serialised, worker two's text would land after
    // worker one's Enter.
    let stamps = fs::read_to_string(p.dir.join("stamps.log")).unwrap();
    let texts: Vec<&str> = stamps
        .lines()
        .filter(|l| l.contains("-l -- 'sync now'"))
        .collect();
    let enters: Vec<&str> = stamps
        .lines()
        .filter(|l| l.contains("send-keys") && l.ends_with("Enter"))
        .collect();
    assert_eq!(texts.len(), 3, "{stamps}");
    assert_eq!(enters.len(), 3, "{stamps}");
    let first_enter = enters
        .iter()
        .map(|l| l.split_whitespace().next().unwrap())
        .min()
        .unwrap();
    for text in &texts {
        let stamp = text.split_whitespace().next().unwrap();
        assert!(
            stamp < first_enter,
            "the text sends must precede the first Enter:\n{texts:?}\n{enters:?}"
        );
    }
}

/// A settled worker is not revived by delivery. Broadcasting to a finished team
/// used to flip every member back to `running`, so the next wait hung on
/// workers that had already reported.
#[test]
fn a_send_does_not_revive_a_settled_worker() {
    let p = Project::new("send-settled");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "kid", "done"]);
    assert!(ok, "{err}");

    let (ok, _, err) = p.run(&["worker", "send", "kid", "one more thing"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.split("\"name\":\"kid\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"done\""),
        "a delivered message changed the status: {out}"
    );
}

/// The message log names the sender, so a parent with several children can
/// tell them apart without a naming convention in the text.
#[test]
fn a_send_from_a_worker_names_the_sender() {
    let p = Project::new("send-from");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "kid", "--task", "y"],
        &[("MX_PARENT", "lead")],
    );
    assert!(ok, "{err}");

    let (ok, _, err) = p.run_env(
        &["worker", "send", "kid", "status: fine"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"from\":\"lead\""), "{out}");
}

/// T4 (comm08/comm04): a message is data typed into the recipient pane,
/// not keys for its TUI. ESC sequences and C0 controls (`^C`, `^U`, BEL,
/// a lone CR) must be stripped before `send-keys -l`, so a minimally
/// trusted sender (the `parent-only` preset is `message_parent` alone)
/// cannot drive the parent harness terminal beyond prompt text.
///
/// Red on the base by code reading: `send_as` checked only non-empty
/// and `type_text` passed the text verbatim to `send-keys -l --`.
#[test]
fn send_strips_escape_and_c0_controls_before_typing() {
    let p = Project::new("send-sanitize");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");

    let (ok, _, err) = p.run(&[
        "worker",
        "send",
        "kid",
        "go\x1b[31mred\x1b[0m \x03stop\x15now\rhere\x07",
    ]);
    assert!(ok, "{err}");
    let sent = sent_texts(&p);
    assert!(sent.contains("gored stopnowhere"), "{sent:?}");
    assert!(!sent.contains('\x1b'), "raw ESC reached the pane: {sent:?}");
    assert!(!sent.contains('\x03'), "raw ^C reached the pane: {sent:?}");
    assert!(!sent.contains("[31m"), "CSI body reached the pane: {sent:?}");
    assert!(!sent.contains('\r'), "raw CR reached the pane: {sent:?}");

    // The message log records what was actually typed, not the raw bytes.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("gored stopnowhere"), "{out}");
    assert!(!out.contains("[31m"), "{out}");
}

/// T4 (comm08): in a multiline send the text travels as one bracketed
/// paste (`load-buffer` + `paste-buffer -p`). An embedded
/// `ESC[201~` would close that paste early in the recipient TUI and
/// let the tail act as keys, a lone CR would fragment under `send-keys
/// -l` semantics, and C0 bytes have no business in pasted prompt text.
///
/// Red on the base by code reading: `type_text` fed the payload to
/// `load-buffer` verbatim.
#[test]
fn multiline_send_neutralizes_an_outgoing_bracketed_paste_end() {
    let p = Project::new("send-paste-sanitize");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");

    let (ok, _, err) = p.run(&[
        "worker",
        "send",
        "kid",
        "first\x1b[201~injected\nsecond\x03line\ttabbed\r\nthird",
    ]);
    assert!(ok, "{err}");
    assert!(
        p.logged().contains("paste-buffer -d -p -b"),
        "{}",
        p.logged()
    );
    let buffers = fs::read_to_string(p.dir.join("buffers.log")).unwrap_or_default();
    assert!(
        buffers.contains("firstinjected\nsecondline    tabbed\nthird"),
        "{buffers:?}"
    );
    assert!(
        !buffers.contains('\x1b'),
        "raw ESC reached the paste buffer: {buffers:?}"
    );
    assert!(
        !buffers.contains("[201~"),
        "bracketed-paste terminator survived: {buffers:?}"
    );
    assert!(!buffers.contains('\x03'), "raw ^C in paste: {buffers:?}");
    assert!(!buffers.contains('\r'), "raw CR in paste: {buffers:?}");
}

/// T4: a message that is only terminal controls sanitizes to nothing.
/// It must be refused like an empty message, and above all it must not
/// press Enter into the recipient pane, where an Enter would submit
/// whatever the operator already parked in that composer.
///
/// Red on the base by code reading: the trim check ran on the raw
/// text (controls are not whitespace), so the send typed the raw
/// controls and pressed Enter, exiting 0.
#[test]
fn a_controls_only_message_is_rejected_without_pressing_enter() {
    let p = Project::new("send-controls-only");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");
    let stamp_lines = || {
        fs::read_to_string(p.dir.join("stamps.log"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let before = stamp_lines();

    let (ok, _, err) = p.run(&["worker", "send", "kid", "\x03\x1b[31m\x15"]);
    assert!(
        !ok,
        "a message that is only terminal controls must be refused"
    );
    assert!(err.contains("empty"), "{err}");
    assert_eq!(
        stamp_lines(),
        before,
        "no keystroke, Enter included, may reach the pane"
    );

    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}

/// T4 (comm04/comm10): `confirm_submitted` used to return `()` and
/// only log, so `send_as` returned `Ok` and MCP answered "Message
/// sent" for a text still sitting in the recipient composer. The
/// result must propagate: CLI exits non-zero, no message-log line
/// claims delivery, and MCP answers `isError:true`.
///
/// Red on the base by code reading: `confirm_submitted(...);` was
/// called for its log line and its outcome discarded.
#[test]
fn a_message_still_parked_in_the_composer_is_not_a_success() {
    let p = Project::new("send-parked-honest");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");
    // The fake pane capture is static, so the payload still shows on
    // the input line after the recovery Enter as well.
    let pane = [("MX_FAKE_PANE", "composer: parked-tail")];
    let stamp_lines = || {
        fs::read_to_string(p.dir.join("stamps.log"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let before = stamp_lines();

    let (ok, _, err) = p.run_env(&["worker", "send", "kid", "parked-tail"], &pane);
    assert!(
        !ok,
        "CLI must not affirm a parked message was delivered: {err}"
    );
    assert!(err.contains("parked"), "{err}");
    assert_eq!(
        stamp_lines() - before,
        3,
        "text, first Enter, one recovery Enter"
    );

    // No message-log line claims the parked text was delivered.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");

    // Same honest ack on the MCP surface.
    let call = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"message_worker\",\"arguments\":{\"name\":\"kid\",\"message\":\"parked-tail\"}}}\n";
    let out = mcp_call(&p, &pane, call);
    assert!(
        out.contains("\"isError\":true"),
        "MCP must not answer Message sent for a parked message: {out}"
    );
    assert!(out.contains("parked"), "{out}");
}
