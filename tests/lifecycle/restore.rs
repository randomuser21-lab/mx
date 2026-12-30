use crate::common::*;
use crate::helpers::record_text_field;
use std::fs;

/// P3-A (d): `restore` after a reboot reattaches the SAME incarnation
/// (its tmux session vanished, the worker did not): the token survives.
#[test]
fn restore_preserves_the_incarnation_token() {
    let p = Project::new("incarnation-restore");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "worker", "--task", "do it"]);
    assert!(ok, "{err}");
    let before = record_text_field(&p, "worker", "incarnation");
    p.set_fake_sessions("");
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}\n{out}");
    assert_eq!(
        before,
        record_text_field(&p, "worker", "incarnation"),
        "restore/resume of the same incarnation must keep its token"
    );
}

/// A worker that spawns another must be its direct parent. Reading the
/// caller parent instead attached the grandchild to the lead.
#[test]
fn restore_keeps_a_root_worker_rooted() {
    let p = Project::new("restore-root");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "x"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    // Simulate a reboot, then restore while an unrelated worker identity is
    // present in the environment (as it would be inside a harness session).
    p.set_fake_sessions("");
    let (ok, out, err) = p.run_env(&["restore"], &[("MX_WORKER", "child")]);
    assert!(ok, "{err}\n{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    let lead = json
        .split("{\"name\":\"lead\"")
        .nth(1)
        .unwrap_or_else(|| panic!("lead missing: {json}"));
    assert!(lead.contains("\"parent\":\"\""), "{lead}");
    assert!(lead.contains("\"depth\":0"), "{lead}");
}

#[test]
fn restore_recreates_only_missing_live_workers() {
    let p = Project::new("restore");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alive", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "dead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "finished", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "finished", "done"]);
    assert!(ok, "{err}");

    // Simulate a reboot: the tmux server lost every session except one.
    p.set_fake_sessions("mx-alive\n");
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}");
    assert!(out.contains("dead"), "{out}");
    assert!(!out.contains("alive"), "{out}");
    assert!(!out.contains("finished"), "{out}");
    let sessions = p.fake_sessions();
    assert!(sessions.contains("mx-dead"));
    assert!(!sessions.contains("mx-finished"));
    let log = p.logged();
    assert_eq!(log.matches("new-session -d -s mx-alive").count(), 1);
}

#[test]
fn restore_skips_a_paused_worker() {
    let p = Project::new("restore-paused");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "pausedw", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "pausedw", "paused"]);
    assert!(ok, "{err}");
    p.set_fake_sessions("");
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}\n{out}");
    assert!(!out.contains("pausedw"), "{out}");
    let sessions = p.fake_sessions();
    assert!(!sessions.contains("mx-pausedw"), "{sessions}");
}

/// `restore` now skips every terminal status, not just `paused`: a record that
/// ended in `error` or `denied` must not be respawned at boot, and the
/// already-terminal `killed`/`done` stay skipped as before. A live `running`
/// record is the positive control that proves the pass actually ran.
#[test]
fn restore_skips_error_and_denied_records() {
    let p = Project::new("restore-terminal");
    write_config(&p.dir);
    // One record per status, written straight to disk so they are present at
    // boot with their session already gone (empty `sessions` file).
    let records = [
        ("err", "error"),
        ("den", "denied"),
        ("kil", "killed"),
        ("don", "done"),
        ("run", "running"),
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
    p.set_fake_sessions("");

    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}\n{out}");

    // error, denied, killed and done are terminal: none is recreated.
    for name in ["err", "den", "kil", "don"] {
        assert!(!out.contains(name), "restore recreated {name}: {out}");
    }
    let sessions = p.fake_sessions();
    for name in ["mx-err", "mx-den", "mx-kil", "mx-don"] {
        assert!(
            !sessions.contains(name),
            "restore spawned {name}: {sessions}"
        );
    }

    // The running record is the control: restore still respawns a live worker.
    assert!(
        out.contains("run"),
        "restore skipped the running worker: {out}"
    );
    let sessions = p.fake_sessions();
    assert!(sessions.contains("mx-run"), "{sessions}");
}

/// LC-02 (SPEC-01 Restore column): restore respawns only
/// `running`/`waiting`/`exited`. A `pending` record with no session is
/// postponed - it must not be launched behind the approver's back - while
/// the running control beside it is still recreated.
#[test]
fn restore_skips_a_pending_worker_and_spawns_nothing_for_it() {
    let p = Project::new("restore-pending");
    write_config(&p.dir);
    write_record(
        &p.dir,
        "pendw.json",
        "pendw",
        "mx-pendw",
        "claude",
        "pending",
        "x",
        "",
    );
    write_record(
        &p.dir,
        "runw.json",
        "runw",
        "mx-runw",
        "claude",
        "running",
        "x",
        "",
    );
    fs::write(p.dir.join("sessions"), "").unwrap();

    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}\n{out}");
    assert!(
        !out.contains("pendw"),
        "restore reported the pending worker: {out}"
    );
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(
        !sessions.contains("mx-pendw"),
        "restore created a session for a pending worker: {sessions}"
    );
    assert!(
        out.contains("runw"),
        "restore skipped the running control: {out}"
    );
    assert!(sessions.contains("mx-runw"), "{sessions}");
    let on_disk = fs::read_to_string(state_dir(&p.dir).join("workers/pendw.json")).unwrap();
    assert!(
        on_disk.contains("\"status\":\"pending\""),
        "pending record moved: {on_disk}"
    );
}
