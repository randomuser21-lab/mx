mod common;

use common::*;
use std::fs;
use std::process::{Command, Stdio};

/// The order of a wait report's pending list is not a contract (it follows
/// registry slot order), so compare the names as sets.
fn pending_is(out: &str, expected: &[&str]) -> bool {
    let Some((_, rest)) = out.split_once("pending: ") else {
        return false;
    };
    let list = rest.split('.').next().unwrap_or("");
    let mut got: Vec<&str> = list.split(", ").collect();
    let mut want: Vec<&str> = expected.to_vec();
    got.sort_unstable();
    want.sort_unstable();
    got == want
}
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
    {"name": "docs", "task": "write it down"}
  ]
}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert!(out.contains("\"created\":["), "{out}");
    assert!(out.contains("\"failed\":[]"), "{out}");
    for name in ["api", "cli", "docs"] {
        assert!(out.contains(&format!("\"name\":\"{name}\"")), "{out}");
    }
    // Every member is on the record with the objective and the same parent.
    let (ok, listed, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    for name in ["api", "cli", "docs"] {
        assert!(listed.contains(&format!("\"name\":\"{name}\"")), "{listed}");
    }
    assert_eq!(
        listed.matches("\"objective\":\"de-risk-mx\"").count(),
        3,
        "{listed}"
    );
    // One team, one objective: the document is folded into each brief. The
    // count is per harness delivery (MX_BRIEF plus the harness's own system
    // prompt), so assert membership rather than an exact duplication count.
    let log = p.logged();
    assert!(
        log.matches("You share the objective `de-risk-mx`").count() >= 3,
        "{log}"
    );
    assert!(log.contains("Goal: harden spawn"), "{log}");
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
    assert!(
        err.contains("wrong"),
        "the error must name the member:\n{err}"
    );
    assert!(
        err.contains("worker 2"),
        "the error must index the member:\n{err}"
    );
    assert!(!p.logged().contains("new-session"), "{}", p.logged());

    fs::write(&spec, r#"{"workers": [{"name": "silent", "task": "   "}]}"#).unwrap();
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
    let leaf_env = [("MX_AGENT", "leaf"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "bud", "--task", "z"],
        &leaf_env,
    );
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
    let (ok, bud, err) = p.run_env(&["worker", "children", "--json", "--depth", "3"], &leaf_env);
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

#[test]
fn wait_scoped_to_an_objective_only_joins_that_team() {
    let p = Project::new("wait-objective");
    write_config(&p.dir);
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

/// `wait` returns as soon as one selected worker is finished, not when every
/// worker finishes: the report names the finished worker and the pending ones,
/// and the call succeeds without waiting for the slow worker's timeout.
#[test]
fn wait_returns_when_one_selected_worker_finishes() {
    let p = Project::new("wait-any-finished");
    write_config(&p.dir);
    for name in ["fast", "slow"] {
        let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
        assert!(ok, "{err}");
    }
    let (ok, _, err) = p.run(&["worker", "status", "fast", "done"]);
    assert!(ok, "{err}");
    // A long timeout: on the old wait-for-all rule this call would block until
    // the deadline and exit non-zero with `slow` still running.
    let (ok, out, err) = p.run(&["worker", "wait", "fast", "slow", "--timeout", "20"]);
    assert!(
        ok,
        "a finished worker must end the wait successfully: {err}\n{out}"
    );
    assert!(out.contains("finished: fast"), "{out}");
    assert!(out.contains("pending: slow"), "{out}");
}

#[test]
fn a_scoped_wait_settles_on_idle_output_only_when_asked() {
    let p = Project::new("wait-idle");
    write_config(&p.dir);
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
    // CLI-04: the deadline passed with both workers still running.
    assert!(!ok, "a timed-out wait must exit non-zero: {err}\n{out}");
    assert!(pending_is(&out, &["one", "two"]), "{out}");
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
    assert!(pending_is(&out, &["one", "two"]), "{out}");
    assert!(out.contains("(idle)"), "{out}");
}

#[test]
fn a_named_wait_does_not_settle_on_idle_output_by_default() {
    let p = Project::new("wait-names-idle");
    write_config(&p.dir);
    for name in ["one", "two"] {
        let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
        assert!(ok, "{err}");
    }
    // An explicit name list is a scope too. Quiet panes whose status is still
    // running must stay pending: reporting them finished invites an
    // orchestrator to launch the next wave on top of live workers.
    let (ok, out, err) = p.run(&["worker", "wait", "one", "two", "--timeout", "1"]);
    // CLI-04: the deadline passed with both workers still running.
    assert!(!ok, "a timed-out wait must exit non-zero: {err}\n{out}");
    assert!(out.contains("finished: none"), "{out}");
    assert!(pending_is(&out, &["one", "two"]), "{out}");
    assert!(!out.contains("(idle)"), "{out}");
}

#[test]
fn waiting_on_an_objective_nobody_uses_is_an_error() {
    let p = Project::new("wait-no-scope");
    write_config(&p.dir);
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
    let config = state_dir(&p.dir).join("config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace("status_hint = false", "status_hint = false\nbrief = false"),
    )
    .unwrap();
    let spec = p.dir.join("parked.json");
    fs::write(
        &spec,
        r#"{"workers": [{"name": "free", "task": "park-me", "harness": "freepi"}]}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run_env(
        &["worker", "spawn-team", "--file", spec.to_str().unwrap()],
        &[("MX_FAKE_COMPOSER", "> ")],
    );
    assert!(ok, "{err}");
    assert!(out.contains("\"warnings\":["), "{out}");
    assert!(out.contains("task still parked"), "{out}");
}

/// `--max-in-flight` and `--memory-budget` turn the batch into a stream: the
/// members start in spec order, up to the cap, and a team the cap covers still
/// produces the old report with no `deferred` key. The settle timeout is short
/// because the fake panes stay alive: the point is that the stream started
/// everyone it was allowed to, not that it waited.
#[test]
fn spawn_team_streams_members_under_a_budget() {
    let p = Project::new("team-stream");
    write_config(&p.dir);
    let spec = p.dir.join("stream.json");
    fs::write(
        &spec,
        r#"{"workers": [
  {"name": "one", "task": "a", "memory_mb": 5200},
  {"name": "two", "task": "b", "memory_mb": 5200}
]}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&[
        "worker",
        "spawn-team",
        "--file",
        spec.to_str().unwrap(),
        "--max-in-flight",
        "2",
        "--memory-budget",
        "15800",
        "--stream-timeout",
        "1",
    ]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("\"failed\":[]"), "{out}");
    assert!(!out.contains("deferred"), "nothing was deferred: {out}");
    for name in ["one", "two"] {
        assert!(out.contains(&format!("\"name\":\"{name}\"")), "{out}");
    }
    // Both members started in one parallel wave, one `new-session` per member;
    // the log order between concurrent spawns is not a contract.
    let log = p.logged();
    let sessions: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("new-session"))
        .collect();
    assert_eq!(sessions.len(), 2, "{log}");
    for name in ["mx-one", "mx-two"] {
        assert!(
            sessions.iter().any(|line| line.contains(name)),
            "{name} did not start: {log}"
        );
    }
}

/// A member that never settles must not wedge the caller: the stream stops at
/// the settle timeout, reports the members it never started as deferred, and
/// exits 1 so an orchestrator cannot read a partial team as success.
#[test]
fn spawn_team_defers_the_rest_when_a_member_never_settles() {
    let p = Project::new("team-defer");
    write_config(&p.dir);
    let spec = p.dir.join("defer.json");
    fs::write(
        &spec,
        r#"{"workers": [
  {"name": "one", "task": "a"},
  {"name": "two", "task": "b"},
  {"name": "three", "task": "c"}
]}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&[
        "worker",
        "spawn-team",
        "--file",
        spec.to_str().unwrap(),
        "--max-in-flight",
        "1",
        "--stream-timeout",
        "1",
    ]);
    assert!(
        !ok,
        "a partial team read as success\nok={ok}\nout={out}\nerr={err}"
    );
    assert!(out.contains("\"name\":\"one\""), "out={out}\nerr={err}");
    assert!(out.contains("\"deferred\":[\"two\",\"three\"]"), "{out}");
    // The deferred members were never started: no session, no record.
    let log = p.logged();
    assert_eq!(log.matches("new-session").count(), 1, "{log}");
    let (ok, listed, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(listed.contains("\"name\":\"one\""), "{listed}");
    assert!(!listed.contains("\"name\":\"two\""), "{listed}");
    assert!(err.is_empty(), "{err}");
}

/// The budget fields are part of the spec, so a spec a worker writes carries
/// them and a hand-written one is refused when it is nonsense.
#[test]
fn spawn_team_spec_carries_the_budget_and_refuses_a_bad_one() {
    let p = Project::new("team-spec-budget");
    write_config(&p.dir);
    let spec = p.dir.join("budget.json");
    fs::write(
        &spec,
        r#"{"max_in_flight": 2, "memory_budget_mb": 15800, "stream_timeout_secs": 1, "workers": [
  {"name": "one", "task": "a", "memory_mb": 5200},
  {"name": "two", "task": "b"}
]}"#,
    )
    .unwrap();
    // Two members and a cap of two: the stream starts both and never waits.
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("\"name\":\"one\""), "{out}");
    assert!(out.contains("\"name\":\"two\""), "{out}");

    // A fresh project: the assertion is that nothing started, and the log of
    // the successful run above would otherwise answer for both.
    let bad = Project::new("team-spec-budget-bad");
    write_config(&bad.dir);
    let spec = bad.dir.join("budget.json");
    fs::write(
        &spec,
        r#"{"workers": [{"name": "one", "task": "a", "memory_mb": "lots"}]}"#,
    )
    .unwrap();
    let (ok, _, err) = bad.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok, "a non-numeric memory_mb was accepted");
    assert!(err.contains("memory_mb"), "{err}");
    assert!(!bad.logged().contains("new-session"), "{}", bad.logged());
}

/// The flags are validated before anything starts, and an unknown one still
/// names the usage.
#[test]
fn spawn_team_refuses_a_nonsense_budget_flag() {
    let p = Project::new("team-bad-flag");
    write_config(&p.dir);
    let spec = p.dir.join("ok.json");
    fs::write(&spec, r#"{"workers": [{"name": "one", "task": "a"}]}"#).unwrap();
    for (flag, value) in [
        ("--max-in-flight", "many"),
        ("--memory-budget", "-1"),
        // Zero means "not set" in a spec, so it cannot mean "one" here.
        ("--max-in-flight", "0"),
        ("--memory-budget", "0"),
        ("--stream-timeout", "0"),
    ] {
        let (ok, _, err) = p.run(&[
            "worker",
            "spawn-team",
            "--file",
            spec.to_str().unwrap(),
            flag,
            value,
        ]);
        assert!(!ok, "{flag} {value} was accepted");
        assert!(err.contains(flag), "{err}");
    }
    assert!(!p.logged().contains("new-session"), "{}", p.logged());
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
    // The full clause order and separators are the CLI contract: a reader
    // that drops `errors:` misreads a wedged worker as still running.
    assert!(
        out.contains("finished: none. pending: none. errors: wedged ("),
        "{out}"
    );
    assert!(out.contains("finished: none"), "{out}");
    assert!(out.contains("errors: wedged ("), "{out}");
    assert!(out.contains("deepseek-v4.1-flash-1017"), "{out}");
    assert!(!out.contains("finished: wedged"), "{out}");
    assert!(out.contains("wedged (error)=running"), "{out}");
}

/// The scrollback cap is re-applied for every session in one process: a
/// per-socket "already set" memo would survive a server that died and respawned
/// (all workers killed), leaving the new server at the 50000-line default. A
/// three-member team spawns three sessions in one process, so the cap must be
/// emitted three times.
#[test]
fn spawn_team_reapplies_the_scrollback_cap_per_session() {
    let p = Project::new("team-history");
    write_config(&p.dir);
    let spec = p.dir.join("team.json");
    fs::write(
        &spec,
        r#"{
  "workers": [
    {"name": "one", "task": "a"},
    {"name": "two", "task": "b"},
    {"name": "three", "task": "c"}
  ]
}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(ok, "{err}");
    // The exact chained argv is the contract (src/tmux/session.rs
    // `limit_scrollback`): one fork per spawn, both options riding it.
    let logged = p.logged();
    let cap_lines = logged
        .lines()
        .filter(|l| l.contains("set-option -g history-limit"))
        .count();
    assert_eq!(
        cap_lines, 3,
        "the cap must ride every spawn, not once per socket: {logged}"
    );
    assert!(
        logged
            .lines()
            .filter(|l| l.contains("set-option -g history-limit"))
            .all(|l| {
                l.contains("set-option -g history-limit 2000")
                    && l.contains("set-option -g status-interval 0")
            }),
        "the cap rides the exact two-option chain: {logged}"
    );
}

/// Turn on `general.default_approve` in the fixture config: every spawn
/// must then be recorded `pending` instead of launching its harness.
fn enable_default_approve(p: &Project) {
    let config = state_dir(&p.dir).join("config.toml");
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

/// T3: a team is a spawn like any other. `TeamSpec::requests` leaves
/// `pending` at the `SpawnRequest` default (`false`), so CLI `spawn-team`
/// launched every member even under `general.default_approve = true`. It
/// must now record the members as `pending`, with no session created.
#[test]
fn spawn_team_honours_default_approve() {
    let p = Project::new("team-default-approve");
    write_config(&p.dir);
    enable_default_approve(&p);

    // CLI path.
    let spec = p.dir.join("team.json");
    fs::write(
        &spec,
        r#"{"workers": [{"name": "cli-one", "task": "a"}, {"name": "cli-two", "task": "b"}]}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("\"name\":\"cli-one\""), "{out}");
    assert!(out.contains("\"name\":\"cli-two\""), "{out}");

    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["cli-one", "cli-two"] {
        assert!(
            record_segment(&json, name).contains("\"status\":\"pending\""),
            "{name} must stay pending under default_approve: {json}"
        );
    }
    let sessions = p.fake_sessions();
    for name in ["cli-one", "cli-two"] {
        assert!(!sessions.contains(&format!("mx-{name}")), "{sessions}");
    }
}

/// `--no-approve` overrides `general.default_approve = true` for a team, so
/// every member launches instead of being recorded pending.
#[test]
fn spawn_team_no_approve_overrides_default_approve() {
    let p = Project::new("team-no-approve");
    write_config(&p.dir);
    enable_default_approve(&p);

    let spec = p.dir.join("team.json");
    fs::write(&spec, r#"{"workers": [{"name": "live-one", "task": "a"}]}"#).unwrap();
    let (ok, out, err) = p.run(&[
        "worker",
        "spawn-team",
        "--file",
        spec.to_str().unwrap(),
        "--no-approve",
    ]);
    assert!(ok, "{err}\n{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        !record_segment(&json, "live-one").contains("\"status\":\"pending\""),
        "--no-approve must launch the member: {json}"
    );
    assert!(
        p.fake_sessions().contains("mx-live-one"),
        "{}",
        p.fake_sessions()
    );
}

/// A streaming budget orders *running* members: pending members hold no
/// session, no slot and never settle, so under `default_approve` a team
/// must record every member at once instead of stalling on the settle wait
/// and deferring the rest of the team.
#[test]
fn streaming_spawn_team_under_default_approve_records_every_member() {
    let p = Project::new("team-approve-stream");
    write_config(&p.dir);
    enable_default_approve(&p);

    // CLI path, budget of one in flight and a one-second settle.
    let spec = p.dir.join("stream-team.json");
    fs::write(
        &spec,
        r#"{"workers": [{"name": "cli-stream-one", "task": "a"}, {"name": "cli-stream-two", "task": "b"}]}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&[
        "worker",
        "spawn-team",
        "--file",
        spec.to_str().unwrap(),
        "--max-in-flight",
        "1",
        "--stream-timeout",
        "1",
    ]);
    assert!(ok, "{err}\n{out}");
    assert!(!out.contains("deferred"), "{out}");

    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["cli-stream-one", "cli-stream-two"] {
        assert!(
            record_segment(&json, name).contains("\"status\":\"pending\""),
            "{name} must be recorded pending, not deferred: {json}"
        );
    }
}

/// T9: `team_spec_from_json` parses the CLI `--file` surface, and an unknown
/// field at either level is rejected there — naming the field (and
/// `workers[i].field` for a member) — before anyone is started.
#[test]
fn spawn_team_rejects_unknown_top_and_member_fields_without_starting_anyone() {
    let p = Project::new("team-strict-fields");
    write_config(&p.dir);
    let spec = p.dir.join("strict.json");

    fs::write(
        &spec,
        r#"{"workers":[{"name":"one","task":"a"}],"objctive":"x"}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok, "an unknown top-level field was accepted");
    assert!(err.contains("objctive"), "{err}");
    assert!(err.contains("did you mean `objective`"), "{err}");
    assert!(
        !p.logged().contains("new-session"),
        "a rejected spec started a session:\n{}",
        p.logged()
    );

    fs::write(
        &spec,
        r#"{"workers":[{"name":"one","task":"a"},{"name":"two","task":"b","harnes":"codex"}]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok, "an unknown member field was accepted");
    assert!(err.contains("workers[1].harnes"), "{err}");
    assert!(err.contains("workers[1].harness"), "{err}");
    assert!(
        !p.logged().contains("new-session"),
        "a rejected spec started a session:\n{}",
        p.logged()
    );
}

/// Write a spec of `count` members, the last one with `last` added to it.
fn write_members(p: &Project, count: usize, last: &str) -> String {
    let members: Vec<String> = (1..=count)
        .map(|i| {
            let extra = if i == count { last } else { "" };
            format!("{{\"name\":\"m{i}\",\"task\":\"job {i}\"{extra}}}")
        })
        .collect();
    let spec = p.dir.join("members.json");
    fs::write(&spec, format!("{{\"workers\":[{}]}}", members.join(","))).unwrap();
    spec.to_string_lossy().to_string()
}

/// The sessions of the fake tmux, sorted, without its pane-id bookkeeping.
fn open_sessions(p: &Project) -> Vec<String> {
    let text = p.fake_sessions();
    let mut names: Vec<String> = text
        .lines()
        .filter(|line| !line.contains('\t'))
        .map(str::to_string)
        .collect();
    names.sort();
    names
}

/// Everything known before the first launch is checked before it: a member
/// whose harness is not installed, or whose task no program can be started
/// with, starts nobody.
#[test]
fn spawn_team_with_a_member_that_cannot_launch_starts_nobody() {
    let p = Project::new("team-cannot-launch");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.ghost]\ncommand = \"mx-no-such-binary\"\n\n[harnesses.plain]\ncommand = \"echo\"\n",
    );
    fs::write(&config, text).unwrap();
    for (last, wanted) in [
        (",\"harness\":\"ghost\"", "not installed"),
        (
            ",\"harness\":\"plain\",\"model\":\"opus\"",
            "takes no model",
        ),
        ("", "too long"),
    ] {
        let spec = write_members(&p, 3, last);
        if wanted == "too long" {
            let text = fs::read_to_string(&spec).unwrap();
            fs::write(&spec, text.replace("job 3", &"x".repeat(200_000))).unwrap();
        }
        let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", &spec]);
        assert!(!ok, "{out}");
        assert!(err.contains(wanted), "{err}");
        assert!(err.contains("worker 3 (`m3`)"), "{err}");
    }
    assert!(!p.logged().contains("new-session"), "{}", p.logged());
    assert_eq!(p.fake_sessions(), "");
}

/// More members than launch threads: each of them starts, once.
#[test]
fn spawn_team_starts_a_team_larger_than_its_launch_pool() {
    let p = Project::new("team-large");
    write_config(&p.dir);
    let spec = write_members(&p, 24, "");
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", &spec]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("\"failed\":[]"), "{out}");
    assert_eq!(p.logged().matches("new-session").count(), 24);
    let mut wanted: Vec<String> = (1..=24).map(|i| format!("mx-m{i}")).collect();
    wanted.sort();
    assert_eq!(open_sessions(&p), wanted);
}

/// 512 members pass the size limit and 513 do not. The 512 are stopped by the
/// check of their last member, so that the test starts nobody.
#[test]
fn a_team_is_at_most_512_members() {
    let p = Project::new("team-limit");
    write_config(&p.dir);
    let spec = write_members(&p, 512, ",\"harness\":\"no-such-harness\"");
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", &spec]);
    assert!(!ok);
    assert!(err.contains("worker 512 (`m512`)"), "{err}");
    let spec = write_members(&p, 513, "");
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", &spec]);
    assert!(!ok);
    assert!(err.contains("a team is at most 512 workers"), "{err}");
    assert!(!p.logged().contains("new-session"), "{}", p.logged());
}

/// A relative directory and a symbolic link are resolved before they are
/// compared: they used to be refused as "not the same directory".
#[test]
fn spawn_team_accepts_any_spelling_of_its_directory() {
    let p = Project::new("team-dir");
    write_config(&p.dir);
    std::os::unix::fs::symlink(&p.dir, p.dir.join("link")).unwrap();
    for (name, dir) in [("dot", "."), ("link", "./link")] {
        let spec = p.dir.join("dir.json");
        fs::write(
            &spec,
            format!(
                r#"{{"directory": "{dir}", "workers": [{{"name": "{name}", "task": "a"}}, {{"name": "{name}2", "task": "b"}}]}}"#
            ),
        )
        .unwrap();
        let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
        assert!(ok, "{err}\n{out}");
    }
}

/// Run `spawn-team` in the background, for a stream that needs its members to
/// report while it runs.
fn start_team(p: &Project, spec: &str, flags: &[&str]) -> std::process::Child {
    let path = format!(
        "{}:{}",
        p.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(mx());
    command
        .args(["worker", "spawn-team", "--file", spec])
        .args(flags)
        .current_dir(&p.dir)
        .env("PATH", path);
    scrub_worker_env(&mut command);
    command
        .env("MX_STATE_HOME", p.dir.join("state-home"))
        .env("HOME", p.dir.join("test-home"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Wait until the tmux log has `text` after the session `mx-<name>` was made.
fn wait_in_log(p: &Project, name: &str, text: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let log = p.logged();
        if log
            .find(&format!("new-session -d -s mx-{name} "))
            .is_some_and(|at| log[at..].contains(text))
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "`{text}` never followed the start of {name}:\n{log}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Streaming replaces a finished member right away: with a cap of one, the
/// next member starts as soon as the running one reports done. The command
/// returns after the last launch, while that member still works.
#[test]
fn spawn_team_replaces_each_member_as_it_settles() {
    let p = Project::new("team-rolling");
    write_config(&p.dir);
    let spec = write_members(&p, 3, "");
    let child = start_team(
        &p,
        &spec,
        &["--max-in-flight", "1", "--stream-timeout", "30"],
    );
    // The listing is the stream looking at its members: the start is over, so
    // the status write cannot race its tail.
    wait_in_log(&p, "m1", "list-panes -a");
    assert!(
        !p.logged().contains("new-session -d -s mx-m2"),
        "a second member started while the first was still running:\n{}",
        p.logged()
    );
    let (ok, _, err) = p.run(&["worker", "status", "m1", "done"]);
    assert!(ok, "{err}");
    wait_in_log(&p, "m2", "list-panes -a");
    let (ok, _, err) = p.run(&["worker", "status", "m2", "done"]);
    assert!(ok, "{err}");
    let settled = std::time::Instant::now();
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(output.status.success(), "{out}\n{err}");
    assert!(
        settled.elapsed() < std::time::Duration::from_secs(10),
        "the command waited for the last member to finish"
    );
    assert!(!out.contains("deferred"), "{out}");
    for name in ["m1", "m2", "m3"] {
        assert!(out.contains(&format!("\"name\":\"{name}\"")), "{out}");
    }
}

/// A finished harness that waits at its prompt still uses its memory, so its
/// place is not given away while its session is open.
#[test]
fn a_done_member_keeps_its_share_of_the_memory_budget() {
    let p = Project::new("team-memory");
    write_config(&p.dir);
    let spec = write_members(&p, 2, "");
    let child = start_team(
        &p,
        &spec,
        &["--memory-budget", "100", "--stream-timeout", "3"],
    );
    wait_in_log(&p, "m1", "list-panes -a");
    let (ok, _, err) = p.run(&["worker", "status", "m1", "done"]);
    assert!(ok, "{err}");
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(!output.status.success(), "{out}");
    assert!(out.contains("\"deferred\":[\"m2\"]"), "{out}");
    assert_eq!(open_sessions(&p), ["mx-m1"]);
}

/// `--close-done` closes the session of a done member to make room, and its
/// record still says `done`.
#[test]
fn close_done_makes_room_for_the_next_member() {
    let p = Project::new("team-close-done");
    write_config(&p.dir);
    let spec = write_members(&p, 2, "");
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", &spec, "--close-done"]);
    assert!(!ok && err.contains("--max-in-flight"), "{err}");
    let child = start_team(
        &p,
        &spec,
        &[
            "--memory-budget",
            "100",
            "--close-done",
            "--stream-timeout",
            "30",
        ],
    );
    wait_in_log(&p, "m1", "list-panes -a");
    let (ok, _, err) = p.run(&["worker", "status", "m1", "done"]);
    assert!(ok, "{err}");
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(output.status.success(), "{out}");
    assert!(!out.contains("deferred"), "{out}");
    assert_eq!(open_sessions(&p), ["mx-m2"]);
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        record_segment(&json, "m1").contains("\"status\":\"done\""),
        "{json}"
    );
}

/// A member that waits for its turn has no record, which would look like a dead
/// worker, but its name is taken: nobody else gets it, and `restore` does not
/// launch it.
#[test]
fn the_names_of_waiting_members_are_reserved() {
    let p = Project::new("team-reserved");
    write_config(&p.dir);
    let spec = write_members(&p, 2, "");
    let child = start_team(
        &p,
        &spec,
        &["--max-in-flight", "1", "--stream-timeout", "30"],
    );
    wait_in_log(&p, "m1", "list-panes -a");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "m2", "--task", "x"]);
    assert!(!ok && err.contains("reserved by a team"), "{err}");
    let other = p.dir.join("other.json");
    fs::write(&other, r#"{"workers": [{"name": "m2", "task": "x"}]}"#).unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", other.to_str().unwrap()]);
    assert!(!ok && err.contains("reserved by a team"), "{err}");
    let (ok, _, err) = p.run(&["restore"]);
    assert!(ok, "{err}");
    assert_eq!(open_sessions(&p), ["mx-m1"]);
    // A member that is gone makes room for the next one.
    let (ok, _, err) = p.run(&["worker", "kill", "m1", "--forget"]);
    assert!(ok, "{err}");
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(output.status.success(), "{out}");
    assert_eq!(open_sessions(&p), ["mx-m2"]);
}

/// More pending members than one group: every one of them is recorded.
#[test]
fn a_large_team_waits_for_approval_as_a_whole() {
    let p = Project::new("team-large-pending");
    write_config(&p.dir);
    let spec = write_members(&p, 40, "");
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", &spec, "--approve"]);
    assert!(ok, "{err}\n{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert_eq!(json.matches("\"status\":\"pending\"").count(), 40, "{json}");
}
