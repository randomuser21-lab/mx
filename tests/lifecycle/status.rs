use crate::common::*;
use std::fs;

#[test]
fn status_done_can_infer_agent_from_environment() {
    let p = Project::new("env");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "envagent", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["status", "done"],
        &[
            ("MX_AGENT", "envagent"),
            ("MX_PROJECT", p.dir.to_str().unwrap()),
        ],
    );
    assert!(ok, "{err}");
    let (_, out, _) = p.run(&["list", "--json"]);
    assert!(out.contains("\"status\":\"done\""));
}

#[test]
fn explicit_status_survives_a_stopped_session() {
    let p = Project::new("status");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "finished", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["status", "finished", "done"]);
    assert!(ok, "{err}");
    // Simulate the session disappearing outside mx (crash, manual kill).
    p.set_fake_sessions("");
    let (_, out, _) = p.run(&["list", "--json"]);
    assert!(out.contains("\"status\":\"done\""), "{out}");
}

/// A harness subagent can lose `MX_AGENT` but keeps `MX_WORKER`. Reporting
/// completion must still resolve the worker instead of failing usage.
#[test]
fn status_done_falls_back_to_mx_worker() {
    let p = Project::new("status-worker-env");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "solo", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run_env(&["worker", "status", "done"], &[("MX_WORKER", "solo")]);
    assert!(ok, "{err}");
    assert!(out.contains("solo done"), "{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"done\""), "{json}");
}

/// `killed` is a closed session, not a label: a status write that only renamed
/// the record left a live harness the dashboard still showed as a session.
#[test]
fn a_status_write_cannot_set_killed() {
    let p = Project::new("status-killed");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "kid", "killed"]);
    assert!(!ok);
    assert!(err.contains("mx worker kill"), "{err}");
    // The record is untouched...
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.split("\"name\":\"kid\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"running\""),
        "{out}"
    );
    // ...and the command that owns the state still works.
    let (ok, _, err) = p.run(&["worker", "kill", "kid"]);
    assert!(ok, "{err}");
}

/// LC-01 (SPEC-01 §4 Channel column): the per-worker status channel gets
/// exactly the Direct rule, judged on the fresh record at merge time. A
/// `running` report for a `done` worker is consumed and logged, never
/// applied; a `killed` report is not even channel vocabulary (only
/// `mx worker kill` writes `killed`).
#[test]
fn status_channel_cannot_revive_a_terminal_worker_or_set_killed() {
    let p = Project::new("lc01-channel");
    write_config(&p.dir);
    spawn_one(&p, "chan");
    let (ok, _, err) = p.run(&["worker", "status", "chan", "done"]);
    assert!(ok, "{err}");
    let record = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = state_dir(&p.dir)
        .join("status")
        .join(format!("{stem}.status"));
    fs::create_dir_all(channel.parent().unwrap()).unwrap();
    fs::write(&channel, "running\n9999999999\n").unwrap();

    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let chan = json.split("\"name\":\"chan\"").nth(1).unwrap();
    assert!(
        chan.contains("\"status\":\"done\""),
        "channel revived a done worker: {chan}"
    );
    assert!(!channel.exists(), "refused channel report was not consumed");

    // `killed` through the channel: consumed, never applied.
    spawn_one(&p, "chank");
    let record = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| fs::read_to_string(path).is_ok_and(|text| text.contains("\"chank\"")))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = state_dir(&p.dir)
        .join("status")
        .join(format!("{stem}.status"));
    fs::write(&channel, "killed\n9999999999\n").unwrap();
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let chank = json.split("\"name\":\"chank\"").nth(1).unwrap();
    assert!(
        chank.contains("\"status\":\"running\""),
        "channel set killed: {chank}"
    );
    assert!(!channel.exists(), "killed channel report was not consumed");
}

/// LC-01 (SPEC-01 §4 Direct column): a status write may not revive a
/// settled/absorbing worker or move a `pending` one. `done`/`error`/
/// `paused` revive only through a direct send or a restart, `denied`/`killed`
/// through nothing, and `pending` only through approve/deny/sweep - the
/// CLI `worker status` surface must refuse `-> running` from every one of
/// those sources and leave the record untouched. An identity write on a
/// settable terminal (`done -> done`, a repeated `submit-result`) is a
/// no-op, not a revival, and stays legal (SPEC-01 D4).
#[test]
fn status_writes_cannot_revive_terminal_or_pending_workers() {
    let p = Project::new("lc01-direct");
    write_config(&p.dir);
    let records = [
        ("donw", "done"),
        ("errw", "error"),
        ("pauw", "paused"),
        ("kilw", "killed"),
        ("denw", "denied"),
        ("penw", "pending"),
    ];
    for (name, status) in records {
        write_record(
            &p.dir,
            &format!("{name}.json"),
            name,
            &format!("mx-{name}"),
            "claude",
            status,
            "x",
            "",
        );
    }
    for (name, status) in records {
        let (ok, _out, err) = p.run(&["worker", "status", name, "running"]);
        assert!(!ok, "{name} ({status}) -> running must be refused");
        assert!(
            err.contains("refused"),
            "{name} -> running refusal must name the transition: {err}"
        );
        let on_disk = fs::read_to_string(
            state_dir(&p.dir)
                .join("workers")
                .join(format!("{name}.json")),
        )
        .unwrap();
        assert!(
            on_disk.contains(&format!("\"status\":\"{status}\"")),
            "{name} record moved to {on_disk}"
        );
    }
    // Identity on a settable status is a legal no-op (SPEC-01 D4)...
    let (ok, _out, err) = p.run(&["worker", "status", "donw", "done"]);
    assert!(ok, "done -> done must stay legal: {err}");
    // ...but non-settable targets stay refused however they are reached.
    let (ok, _out, err) = p.run(&["worker", "status", "donw", "pending"]);
    assert!(!ok, "pending is not a settable target: {err}");
    assert!(err.contains("invalid status"), "{err}");
}

/// Reading one worker's state was a usage error: `mx worker status NAME` was
/// parsed as `NAME STATE` with the state missing, so the orchestrator's only
/// option was `list --json` and grep. The read prints the state, the harness
/// and, when something is wrong, the liveness the record already carries.
#[test]
fn worker_status_name_reads_a_diagnosis() {
    let p = Project::new("status-read");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "p2-inbox", "--task", "x"]);
    assert!(ok, "{err}");

    let (ok, out, err) = p.run(&["worker", "status", "p2-inbox"]);
    assert!(ok, "{err}");
    assert!(out.contains("p2-inbox running ("), "{out}");
    assert!(out.contains("old)"), "{out}");
    assert!(out.contains("harness claude"), "{out}");
    // A healthy worker says nothing about its health.
    assert!(!out.contains("health"), "{out}");

    // A wedged harness keeps its status and names the cause.
    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}}";
    let (ok, out, err) = p.run_env(
        &["worker", "status", "p2-inbox"],
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
    );
    assert!(ok, "{err}");
    assert!(out.contains("health error"), "{out}");
    assert!(out.contains("deepseek-v4.1-flash-1017"), "{out}");
    assert!(out.contains("running"), "{out}");

    // The write form still writes, and the read shows what it wrote.
    let (ok, _, err) = p.run(&["worker", "status", "p2-inbox", "waiting"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "status", "p2-inbox"]);
    assert!(ok, "{err}");
    assert!(out.contains("p2-inbox waiting"), "{out}");

    // An unknown name is an error, not an empty diagnosis.
    let (ok, _, err) = p.run(&["worker", "status", "nobody"]);
    assert!(!ok);
    assert!(err.contains("unknown worker `nobody`"), "{err}");

    // From the orchestrator with no argument there is still nothing to read.
    let (ok, _, err) = p.run(&["worker", "status"]);
    assert!(!ok);
    assert!(err.contains("usage: mx worker status"), "{err}");
}

/// Reading a status is not writing one: a worker may read any worker's status
/// and may write its own record's, and control is CLI-only.
#[test]
fn a_worker_reads_and_writes_a_status() {
    let p = Project::new("status-read-write");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "child", "--task", "y"]);
    assert!(ok, "{err}");
    let child = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];

    let (ok, out, err) = p.run_env(&["worker", "status", "lead"], &child);
    assert!(ok, "a read is not a write: {err}");
    assert!(out.contains("lead"), "{out}");

    let (ok, _, err) = p.run_env(&["worker", "status", "lead", "done"], &child);
    assert!(ok, "a worker may write a status from the CLI: {err}");
    let (_, out, _) = p.run(&["worker", "status", "lead"]);
    assert!(out.contains("lead done"), "{out}");
}

/// CLI-05: the invalid-status message lists only settable targets --
/// `killed` is set by `mx worker kill`, never a status-write target.
#[test]
fn invalid_status_message_does_not_list_killed() {
    let p = Project::new("status-invalid-list");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "w", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "w", "bogus"]);
    assert!(!ok);
    assert!(
        err.contains("(use running, waiting, done, error, paused)"),
        "{err}"
    );
    assert!(!err.contains("killed"), "killed listed as a target: {err}");
    let (ok, _, err) = p.run(&["worker", "status", "w", "killed"]);
    assert!(!ok);
    assert!(err.contains("mx worker kill"), "{err}");
}
