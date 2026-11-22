mod common;

use std::fs;
use common::*;
#[test]
fn spawn_team_starts_every_member_from_one_spec() {
    let p = Project::new("team");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "de-risk-mx", "Goal: harden spawn"]);
    assert!(ok, "{err}");
    let spec = p.dir.join("team.json");
    fs::write(
        &spec,
        r#"{
  "objective": "de-risk-mx",
  "workers": [
    {"name": "api", "task": "harden the api"},
    {"name": "cli", "task": "harden the cli", "harness": "codex"},
    {"name": "docs", "task": "write it down", "mx_tools": "message_parent"}
  ]
}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert!(out.contains("\"created\":["), "{out}");
    assert!(out.contains("\"failed\":[]"), "{out}");
    for name in ["api", "cli", "docs"] {
        assert!(out.contains(&format!("\"name\":\"{}\"", name)), "{out}");
    }
    // Every member is on the record with the objective and the same parent.
    let (ok, listed, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    for name in ["api", "cli", "docs"] {
        assert!(listed.contains(&format!("\"name\":\"{}\"", name)), "{listed}");
    }
    assert_eq!(listed.matches("\"objective\":\"de-risk-mx\"").count(), 3, "{listed}");
    // One team, one objective: the document is folded into each brief. The
    // count is per harness delivery (MX_BRIEF plus the harness's own system
    // prompt), so assert membership rather than an exact duplication count.
    let log = p.logged();
    assert!(
        log.matches("You share the objective `de-risk-mx`").count() >= 3,
        "{log}"
    );
    assert!(log.contains("Goal: harden spawn"), "{log}");
    // A member inheriting the parent policy is not restricted; the one that
    // named message_parent carries exactly that.
    assert!(listed.contains("\"mx_tools\":[\"message_parent\"]"), "{listed}");
}

/// The whole batch is checked before a single session exists, because a tmux
/// session cannot be rolled back. A failed pre-flight must start nothing.
#[test]
fn spawn_team_preflights_the_whole_batch_first() {
    let p = Project::new("team-preflight");
    write_config(&p.dir);
    let spec = p.dir.join("bad.json");
    fs::write(
        &spec,
        r#"{"workers": [
  {"name": "same", "task": "one"},
  {"name": "same", "task": "two"}
]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok, "a repeated name was accepted");
    assert!(err.contains("repeats the name `same`"), "{err}");
    assert!(
        !p.logged().contains("new-session"),
        "a rejected batch started a session:\n{}",
        p.logged()
    );

    fs::write(
        &spec,
        r#"{"workers": [
  {"name": "good", "task": "fine"},
  {"name": "wrong", "task": "x", "harness": "no-such-harness"}
]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("no-such-harness"), "{err}");
    // The report names the member that failed, not the whole batch: an
    // orchestrator rereads the spec it passed, it does not parse prose.
    assert!(err.contains("wrong"), "the error must name the member:\n{err}");
    assert!(err.contains("worker 2"), "the error must index the member:\n{err}");
    assert!(!p.logged().contains("new-session"), "{}", p.logged());

    fs::write(
        &spec,
        r#"{"workers": [{"name": "silent", "task": "   "}]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("has no task"), "{err}");

    fs::write(&spec, r#"{"workers": []}"#).unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("at least one worker"), "{err}");

    fs::write(&spec, r#"{"objective": "lonely"}"#).unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("`workers` array"), "{err}");
}

/// Two members whose names differ only in punctuation map to one tmux
/// session; mx must notice before creating either.
#[test]
fn spawn_team_refuses_two_members_that_share_a_session_name() {
    let p = Project::new("team-session-clash");
    write_config(&p.dir);
    let spec = p.dir.join("clash.json");
    fs::write(
        &spec,
        r#"{"workers": [
  {"name": "api/v1", "task": "one"},
  {"name": "api v1", "task": "two"}
]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok, "two members claimed one session");
    assert!(err.contains("both map to session"), "{err}");
    assert!(!p.logged().contains("new-session"), "{}", p.logged());
}

/// The MCP tool and the CLI verb are one implementation: same spec parser,
/// same report, so a harness and an operator cannot disagree.
#[test]
fn spawn_team_is_reachable_through_mcp() {
    let p = Project::new("team-mcp");
    write_config(&p.dir);
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"spawn_team\",\"arguments\":{\"objective\":\"sweep\",\"workers\":[{\"name\":\"one\",\"task\":\"a\"},{\"name\":\"two\",\"task\":\"b\"}]}}}\n";
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    // The tool result is a string, so the report's own quotes arrive escaped.
    assert!(out.contains(r#"\"created\":["#), "{out}");
    assert!(out.contains(r#"\"name\":\"one\""#), "{out}");
    assert!(out.contains(r#"\"name\":\"two\""#), "{out}");
    assert!(out.contains(r#"\"failed\":[]"#), "{out}");
    let (ok, listed, err) = p.run(&["worker", "list", "--json", "--objective", "sweep"]);
    assert!(ok, "{err}");
    assert!(listed.contains("\"name\":\"one\""), "{listed}");
    assert!(listed.contains("\"name\":\"two\""), "{listed}");
}

/// A restricted worker holding spawn_worker must not fan out: the batch verb
/// is its own capability.
#[test]
fn a_spawn_worker_policy_does_not_grant_spawn_team() {
    let p = Project::new("team-policy");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "lead",
        "--task",
        "x",
        "--mx-tools",
        "spawn_worker",
    ]);
    assert!(ok, "{err}");
    let spec = p.dir.join("t.json");
    fs::write(&spec, r#"{"workers": [{"name": "kid", "task": "y"}]}"#).unwrap();
    let env = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn-team", "--file", spec.to_str().unwrap()],
        &env,
    );
    assert!(!ok, "a spawn_worker-only worker started a team");
    assert!(err.contains("needs the `spawn_team` capability"), "{err}");
    assert!(err.contains("may use: spawn_worker"), "{err}");
}

/// depth is the fan-out knob: one hop is the direct children, two reaches the
/// grandchildren, and both surfaces answer from the same walk.
#[test]
fn children_depth_reaches_the_whole_subtree() {
    let p = Project::new("children-depth");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "spawn", "--name", "leaf", "--task", "y"], &lead);
    assert!(ok, "{err}");
    let leaf = [("MX_AGENT", "leaf"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "spawn", "--name", "bud", "--task", "z"], &leaf);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "other", "--task", "w"]);
    assert!(ok, "{err}");

    let (ok, one, err) = p.run_env(&["worker", "children", "--json"], &lead);
    assert!(ok, "{err}");
    assert!(one.contains("\"name\":\"leaf\""), "{one}");
    assert!(!one.contains("\"name\":\"bud\""), "{one}");
    assert!(!one.contains("\"name\":\"other\""), "{one}");

    let (ok, two, err) = p.run_env(&["worker", "children", "--json", "--depth", "2"], &lead);
    assert!(ok, "{err}");
    assert!(two.contains("\"name\":\"leaf\""), "{two}");
    assert!(two.contains("\"name\":\"bud\""), "{two}");
    assert!(!two.contains("\"name\":\"other\""), "{two}");

    // A grandchild broadcasts to its own subtree, not to its leader's.
    let (ok, bud, err) = p.run_env(&["worker", "children", "--json", "--depth", "3"], &leaf);
    assert!(ok, "{err}");
    assert!(bud.contains("\"name\":\"bud\""), "{bud}");
    assert!(!bud.contains("\"name\":\"leaf\""), "{bud}");

    let (ok, _, err) = p.run_env(&["worker", "children", "--depth", "0"], &lead);
    assert!(!ok, "zero hops is not a subtree");
    assert!(err.contains("at least 1"), "{err}");
    let (ok, _, err) = p.run_env(&["worker", "children", "--depth", "many"], &lead);
    assert!(!ok);
    assert!(err.contains("invalid depth"), "{err}");
    let (ok, _, err) = p.run_env(&["worker", "children", "--nope"], &lead);
    assert!(!ok);
    assert!(err.contains("unknown children option"), "{err}");
}

/// The broadcast tool carries the same depth argument, so a leader addresses
/// the squad it can see.
#[test]
fn message_children_reaches_grandchildren_with_depth() {
    let p = Project::new("children-mcp-depth");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    p.run_env(&["worker", "spawn", "--name", "leaf", "--task", "y"], &lead);
    let leaf = [("MX_AGENT", "leaf"), ("MX_PARENT", "lead")];
    p.run_env(&["worker", "spawn", "--name", "bud", "--task", "z"], &leaf);

    let one = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"message_children\",\"arguments\":{\"message\":\"hold\"}}}\n";
    let out = mcp_call(&p, &lead, one);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("Sent to: leaf."), "{out}");
    let stamped = p.logged();
    assert!(stamped.contains("leaf"), "{stamped}");

    let two = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"message_children\",\"arguments\":{\"message\":\"hold\",\"depth\":2}}}\n";
    let out = mcp_call(&p, &lead, two);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("leaf"), "{out}");
    assert!(out.contains("bud"), "depth 2 skipped the grandchild: {out}");

    let bad = "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"message_children\",\"arguments\":{\"message\":\"x\",\"depth\":0}}}\n";
    let out = mcp_call(&p, &lead, bad);
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("at least 1"), "{out}");
}

#[test]
fn wait_scoped_to_an_objective_only_joins_that_team() {
    let p = Project::new("wait-objective");
    let (ok, _, err) = p.run(&["objective", "write", "sweep", "Goal: sweep"]);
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
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "outsider", "--task", "x"]);
    assert!(ok, "{err}");
    // The member reported; the outsider is still running and is not part of
    // the wait at all, so it must not even appear in the report.
    let (ok, _, err) = p.run(&["worker", "status", "member", "done"]);
    assert!(ok, "{err}");

    let (ok, out, err) = p.run(&["worker", "wait", "--objective", "sweep", "--timeout", "2"]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: member"), "{out}");
    assert!(!out.contains("outsider"), "the outsider leaked in: {out}");

    // A free-form spelling resolves to the same slug as the spawn flag.
    let (ok, out, err) = p.run(&["worker", "wait", "--objective", "Sweep", "--timeout", "2"]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: member"), "{out}");
}

#[test]
fn a_scoped_wait_settles_on_idle_output_only_when_asked() {
    let p = Project::new("wait-idle");
    for name in ["one", "two"] {
        let (ok, _, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            name,
            "--objective",
            "wave",
            "--task",
            "x",
        ]);
        assert!(ok, "{err}");
    }
    // Scoped by default means: only a reported status ends the wait. Both
    // panes are alive and quiet, which must not read as "finished".
    let (ok, out, err) = p.run(&["worker", "wait", "--objective", "wave", "--timeout", "1"]);
    assert!(ok, "{err}");
    assert!(out.contains("pending: one, two"), "{out}");
    assert!(!out.contains("(idle)"), "{out}");

    // Asking for the idle rule ends the wait early, but the panes are still
    // alive: the workers stay in `pending` and are not called finished.
    let (ok, out, err) = p.run(&[
        "worker",
        "wait",
        "--objective",
        "wave",
        "--idle",
        "--timeout",
        "9",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: none"), "{out}");
    assert!(out.contains("pending: one, two"), "{out}");
    assert!(out.contains("(idle)"), "{out}");
}

#[test]
fn a_named_wait_does_not_settle_on_idle_output_by_default() {
    let p = Project::new("wait-names-idle");
    for name in ["one", "two"] {
        let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
        assert!(ok, "{err}");
    }
    // An explicit name list is a scope too. Quiet panes whose status is still
    // running must stay pending: reporting them finished invites an
    // orchestrator to launch the next wave on top of live workers.
    let (ok, out, err) = p.run(&["worker", "wait", "one", "two", "--timeout", "1"]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: none"), "{out}");
    assert!(out.contains("pending: one, two"), "{out}");
    assert!(!out.contains("(idle)"), "{out}");
}

#[test]
fn waiting_on_an_objective_nobody_uses_is_an_error() {
    let p = Project::new("wait-no-scope");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "solo", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _out, err) = p.run(&["worker", "wait", "--objective", "ghost", "--timeout", "1"]);
    assert!(!ok, "an empty scope must not read as a clean join");
    assert!(err.contains("no worker matches"), "{err}");
    assert!(err.contains("ghost"), "{err}");
}
/// A member whose task stayed parked in the composer is a warning the caller
/// must see on stdout: the JSON report is the contract, and a stderr-only log
/// line is invisible to a caller that parses it.
#[test]
fn spawn_team_json_carries_a_parked_task_warning() {
    let p = Project::new("team-parked");
    write_config(&p.dir);
    // The brief is prepended to the task, so the composer's last 32 characters
    // would include the brief. With no brief the tail is the task itself.
    let config = p.dir.join(".multiplexeur/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text.replace("status_hint = false", "status_hint = false\nbrief = false"))
        .unwrap();
    let spec = p.dir.join("parked.json");
    fs::write(
        &spec,
        r#"{"workers": [{"name": "free", "task": "park-me", "harness": "freepi"}]}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run_env(
        &["worker", "spawn-team", "--file", spec.to_str().unwrap()],
        &[("MX_FAKE_PANE", "park-me")],
    );
    assert!(ok, "{err}");
    assert!(out.contains("\"warnings\":["), "{out}");
    assert!(out.contains("task still parked"), "{out}");
}

/// `mx worker wait` used to block for the whole timeout on a wedged worker and
/// then report it under `pending`, which reads exactly like "still working".
/// The error health settles the wait, and the worker is reported under
/// `errors:` with the reason — never under `finished:`, which stays reserved
/// for terminal statuses.
#[test]
fn a_wait_settles_on_a_wedged_worker_and_names_the_error() {
    let p = Project::new("wait-wedged");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "wedged", "--task", "x"]);
    assert!(ok, "{err}");
    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 \
                {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}}";
    // A timeout longer than the test would tolerate: a hang fails here.
    let (ok, out, err) = p.run_env(
        &["worker", "wait", "wedged", "--timeout", "10"],
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
    );
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("finished: none"), "{out}");
    assert!(out.contains("errors: wedged ("), "{out}");
    assert!(out.contains("deepseek-v4.1-flash-1017"), "{out}");
    assert!(!out.contains("finished: wedged"), "{out}");
    assert!(out.contains("wedged (error)=running"), "{out}");
}
