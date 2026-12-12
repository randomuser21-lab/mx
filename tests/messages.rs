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
            sent_text_to(&p, &log, name, "'fall in'"),
            "{name} did not get the text: {log}"
        );
    }
    assert!(!sent_any_to(&p, p.logged().as_str(), "outsider"), "{log}");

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
    assert!(
        !sent_any_to(&p, &logged, "lead"),
        "the caller was messaged: {logged}"
    );
    assert!(sent_any_to(&p, &logged, "kid"), "{logged}");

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

/// A one-line message too long for a single tmux command takes the buffer
/// path, like a multiline one, but without the bracketed markers: a
/// `send-keys -l -- <text>` over the server's message size fails outright
/// with `command too long`, and `mx worker send` reported success anyway.
#[test]
fn an_oversized_single_line_message_travels_through_a_buffer() {
    let p = Project::new("send-big-message");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");

    let message = format!("read this {} tailmarker", "chunk-".repeat(1500));
    assert!(message.len() > 8000, "{} bytes", message.len());
    let (ok, _, err) = p.run(&["worker", "send", "kid", &message]);
    assert!(ok, "{err}");

    let log = p.logged();
    assert!(
        !log.lines().any(|l| l.starts_with("send-keys") && l.contains("chunk-chunk-")),
        "an oversized message still went through send-keys:\n{log}"
    );
    let paste = log
        .lines()
        .find(|l| l.starts_with("paste-buffer"))
        .unwrap_or_else(|| panic!("no paste-buffer call:\n{log}"));
    assert!(
        !paste.contains(" -p "),
        "a single-line message must not be bracketed: {paste}"
    );
    let buffers = fs::read_to_string(p.dir.join("buffers.log")).unwrap_or_default();
    assert!(
        buffers.contains(&message),
        "the whole message must reach the buffer ({} bytes): {buffers:?}",
        buffers.len()
    );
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

/// Locate one worker's on-disk record file (<stem>.json under the local
/// workers dir), by content rather than by guessing the stem.
fn record_file_for(p: &Project, victim: &str) -> std::path::PathBuf {
    let dir = p.dir.join(".mx").join("workers");
    let mut paths: Vec<std::path::PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("workers dir {dir:?}: {e}"))
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext.to_string_lossy() == "json"))
        .collect();
    paths.sort();
    for path in &paths {
        let content = fs::read_to_string(path).unwrap_or_default();
        if content.contains(&format!("\"name\": \"{victim}\""))
            || content.contains(&format!("\"name\":\"{victim}\""))
        {
            return path.clone();
        }
    }
    panic!("no record file for {victim} in {dir:?}: {paths:?}")
}

/// Arm a one-shot mutation of `victim`'s record that fires on the
/// broadcast prescan itself — the `list-panes -a` sweep whose format
/// carries `window_activity`, i.e. after `broadcast` has taken its
/// registry snapshot (`registry::list`) and before any thread sends.
/// The fake tmux installed by `Project::new` lives at `<dir>/tmux`;
/// renaming it aside and dropping a delegating wrapper in its place
/// (generated test artefact in the temp project only, never a tracked
/// file) is what puts the change deterministically *between* prescan
/// snapshot and first send, where a plain sequential test cannot reach.
///
/// `new_status: Some(..)` rewrites the record's `"running"` status;
/// `None` deletes the record file (a kill --forget racing the fan-out).
fn arm_record_mutation_at_prescan(p: &Project, victim: &str, new_status: Option<&str>) {
    let record = record_file_for(p, victim);
    let real = p.dir.join("tmux.real");
    let fake = p.dir.join("tmux");
    fs::rename(&fake, &real).unwrap();
    let marker = p.dir.join("broadcast-prescan-mutated-once");
    fs::write(&marker, "").unwrap();
    let record_arg = shell_quote(&record.display().to_string());
    let mutation = match new_status {
        Some(status) => {
            format!("sed -i 's/\"status\": *\"running\"/\"status\": \"{status}\"/' {record_arg}")
        }
        None => format!("rm -f {record_arg}"),
    };
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in\n*window_activity*)\n  if [ -f {} ]; then\n    rm -f {}\n    {}\n  fi\n  ;;\nesac\nexec {} \"$@\"\n",
        shell_quote(&marker.display().to_string()),
        shell_quote(&marker.display().to_string()),
        mutation,
        shell_quote(&real.display().to_string()),
    );
    fs::write(&fake, script).unwrap();
    {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        #[cfg(unix)]
        let mut perms = fs::metadata(&fake).unwrap().permissions();
        #[cfg(unix)]
        perms.set_mode(0o755);
        #[cfg(unix)]
        fs::set_permissions(&fake, perms).unwrap();
    }
}

fn spawn_objective_pair(p: &Project) {
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "team", "Goal"]);
    assert!(ok, "{err}");
    for name in ["keeper", "victim"] {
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
}

/// S2 (comm09 P1-1, broadcast side): the prescan snapshot is no longer
/// the truth at send time. A worker that settles (`running` -> `done`)
/// after the snapshot — here, mutated by the prescan sweep itself,
/// see `arm_record_mutation_at_prescan` — must be named in `Failed:`,
/// must not receive the text, and must not be revived, while the rest
/// of the scope still delivers (partial failures keep their names).
///
/// Red on the base by code reading: `broadcast` queued the snapshot
/// records and called `send_as` by name with no fresh record check;
/// `send_as` legally delivers to a settled pane (without reviving
/// it) and returns `Ok`, so the base reported the victim delivered.
#[test]
fn broadcast_reports_a_worker_settled_since_the_prescan_without_sending() {
    let p = Project::new("broadcast-settled-since");
    spawn_objective_pair(&p);
    arm_record_mutation_at_prescan(&p, "victim", Some("done"));

    let (ok, out, err) = p.run(&["worker", "broadcast", "--objective", "team", "sync now"]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: keeper"), "{out}");
    assert!(
        out.contains("victim: settled since snapshot"),
        "the settled-since target must be named, not dropped: {out}"
    );
    assert!(out.contains("done"), "{out}");
    let logged = p.logged();
    assert!(
        sent_text_to(&p, &logged, "keeper", "'sync now'"),
        "keeper did not get the text: {logged}"
    );
    assert!(
        !sent_text_to(&p, &logged, "victim", "'sync now'"),
        "the victim settled since the snapshot was typed into: {logged}"
    );
    // And it stays settled: no delivery, no resurrection.
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.split("\"name\":\"victim\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"done\""),
        "victim did not stay done: {out}"
    );
}

/// S2 (comm09 P1-1): same race, terminal state `killed`. A worker
/// killed after the prescan snapshot is named in `Failed:` as killed
/// since the snapshot and receives nothing.
///
/// Red on the base by code reading: with the pane still live in the
/// fake, `send_as` typed the text, its post-send save refused the
/// `killed -> running` transition but still returned `Ok`, so the
/// base reported the killed victim as delivered.
#[test]
fn broadcast_reports_a_worker_killed_since_the_prescan_without_sending() {
    let p = Project::new("broadcast-killed-since");
    spawn_objective_pair(&p);
    arm_record_mutation_at_prescan(&p, "victim", Some("killed"));

    let (ok, out, err) = p.run(&["worker", "broadcast", "--objective", "team", "sync now"]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: keeper"), "{out}");
    assert!(
        out.contains("victim: killed since snapshot"),
        "the killed-since target must be named, not dropped: {out}"
    );
    let logged = p.logged();
    assert!(
        !sent_text_to(&p, &logged, "victim", "'sync now'"),
        "the victim killed since the snapshot was typed into: {logged}"
    );
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.split("\"name\":\"victim\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"killed\""),
        "victim did not stay killed: {out}"
    );
}

/// S2 (comm09 P1-1): a worker whose record disappears after the
/// prescan snapshot (kill --forget racing the fan-out) is signalled
/// by name as disappeared since the snapshot, never silently lost
/// from the report and never resurrected by a save.
///
/// Red on the base by code reading: the base's only signal was
/// `send_as`'s locate error (`worker ... does not exist`), which
/// says nothing about the broadcast snapshot the sender targeted;
/// the fresh re-check is what names the disappearance as such.
#[test]
fn broadcast_reports_a_worker_disappeared_since_the_prescan() {
    let p = Project::new("broadcast-disappeared-since");
    spawn_objective_pair(&p);
    arm_record_mutation_at_prescan(&p, "victim", None);

    let (ok, out, err) = p.run(&["worker", "broadcast", "--objective", "team", "sync now"]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: keeper"), "{out}");
    assert!(
        out.contains("victim: disappeared since snapshot"),
        "the disappeared target must be named, not dropped: {out}"
    );
    let logged = p.logged();
    assert!(
        !sent_text_to(&p, &logged, "victim", "'sync now'"),
        "the disappeared victim was typed into: {logged}"
    );
}

/// S2 boundary (comm04): a worker already settled *in* the snapshot
/// keeps the documented settled-delivery semantics — `send_as`
/// delivers without reviving it. Only a worker that settles *since*
/// the snapshot is skipped by the re-check above; the re-check
/// validates the snapshot, it does not re-decide eligibility.
#[test]
fn broadcast_to_a_worker_settled_before_the_snapshot_still_delivers_without_reviving() {
    let p = Project::new("broadcast-settled-before");
    spawn_objective_pair(&p);
    let (ok, _, err) = p.run(&["worker", "status", "victim", "done"]);
    assert!(ok, "{err}");

    let (ok, out, err) = p.run(&["worker", "broadcast", "--objective", "team", "sync now"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("Delivered to: keeper, victim"),
        "pre-settled snapshot member must still deliver: {out}"
    );
    assert!(out.contains("Failed: none"), "{out}");
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.split("\"name\":\"victim\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"done\""),
        "a delivered message revived the settled worker: {out}"
    );
}
