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
