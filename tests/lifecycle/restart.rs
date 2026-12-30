use crate::common::*;
use crate::helpers::{family, record_number_field, record_text_field};
use std::fs;
use std::path::Path;

/// LC-02: `restart` refuses a `pending` or `denied` worker *before* any
/// session is touched - no `kill-session` reaches tmux, the live session
/// survives and the record is untouched. (Settled `done` workers stay
/// restartable; see `restart_recreates_the_same_agent`.)
#[test]
fn restart_refuses_pending_and_denied_before_any_kill() {
    let p = Project::new("restart-refused");
    write_config(&p.dir);
    for (name, status) in [("denw", "denied"), ("penw", "pending")] {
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
    // Both sessions are live: a restart that killed before refusing
    // would show up in the tmux log and the sessions file.
    fs::write(p.dir.join("sessions"), "mx-denw\nmx-penw\n").unwrap();

    for (name, status) in [("denw", "denied"), ("penw", "pending")] {
        let (ok, _out, err) = p.run(&["worker", "restart", name]);
        assert!(!ok, "restarting a {status} worker must be refused");
        assert!(err.contains(status), "{err}");
        assert!(err.contains("cannot be restarted"), "{err}");
    }
    let log = p.logged();
    assert!(
        !log.contains("kill-session"),
        "a refused restart killed a session: {log}"
    );
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(sessions.contains("mx-denw"), "{sessions}");
    assert!(sessions.contains("mx-penw"), "{sessions}");
    for (name, status) in [("denw", "denied"), ("penw", "pending")] {
        let on_disk = fs::read_to_string(
            state_dir(&p.dir)
                .join("workers")
                .join(format!("{name}.json")),
        )
        .unwrap();
        assert!(
            on_disk.contains(&format!("\"status\":\"{status}\"")),
            "{name} record moved: {on_disk}"
        );
    }
}

/// P3-A (c): `restart` is a new incarnation (same `created` and session,
/// new token), so a snapshot taken before the restart cannot be
/// mistaken for the relaunched worker.
#[test]
fn restart_changes_the_incarnation_token() {
    let p = Project::new("incarnation-restart");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "worker", "--task", "do it"]);
    assert!(ok, "{err}");
    let before = record_text_field(&p, "worker", "incarnation");
    let created_before = record_number_field(&p, "worker", "created");
    let (ok, _, err) = p.run(&["worker", "restart", "worker"]);
    assert!(ok, "{err}");
    let after = record_text_field(&p, "worker", "incarnation");
    assert_ne!(before, after, "restart must mint a new incarnation token");
    assert_eq!(
        created_before,
        record_number_field(&p, "worker", "created"),
        "restart keeps the original creation stamp"
    );
    assert_eq!(
        record_text_field(&p, "worker", "session"),
        "mx-worker",
        "restart keeps the deterministic session name"
    );
}

/// P3-A legacy: a record written before the token existed (no
/// `incarnation`, no `version`) still loads; restarting it mints the
/// first token for the new incarnation.
#[test]
fn legacy_record_without_incarnation_loads_and_restart_mints_one() {
    let p = Project::new("incarnation-legacy");
    write_config(&p.dir);
    write_record(
        &p.dir, "old.json", "old", "mx-old", "claude", "waiting", "x", "",
    );
    fs::write(p.dir.join("sessions"), "mx-old\n").unwrap();
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("\"name\":\"old\""),
        "legacy record must list: {out}"
    );
    let (ok, _, err) = p.run(&["worker", "restart", "old"]);
    assert!(ok, "{err}");
    let minted = record_text_field(&p, "old", "incarnation");
    assert!(
        !minted.is_empty(),
        "restart of a legacy record must mint a token"
    );
}

#[test]
fn restart_recreates_the_same_agent() {
    let p = Project::new("restart");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "worker", "--task", "do it"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["restart", "worker"]);
    assert!(ok, "{err}");
    assert!(out.contains("worker restarted"));
    let (_, out, _) = p.run(&["list", "--json"]);
    assert_eq!(out.matches("\"name\":\"worker\"").count(), 1);
    assert!(p.logged().matches("new-session -d -s mx-worker").count() >= 2);
}

/// A reboot wipes /tmp, so the tmux socket file is gone and `has-session`
/// answers `error connecting to <path> (No such file or directory)` instead of
/// `can't find session`. Reading that as a transport error made `r` in the
/// dashboard and `mx restore` refuse to restart anything after a reboot.
#[test]
fn restart_recreates_a_session_whose_server_died_with_the_machine() {
    let p = Project::new("restart-reboot");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "worker", "--task", "do it"]);
    assert!(ok, "{err}");
    // The server is gone: every tmux call fails to connect. The dashboard
    // refresh must read that as an empty server, not as an unknown state.
    let (ok, _out, err) = p.run_env(&["worker", "list"], &[("MX_FAKE_TMUX_REBOOT", "1")]);
    assert!(ok, "{err}");
    assert!(!err.contains("unavailable"), "{err}");
    let (ok, out, err) = p.run_env(
        &["worker", "restart", "worker"],
        &[("MX_FAKE_TMUX_REBOOT", "1")],
    );
    assert!(ok, "{err}");
    assert!(out.contains("worker restarted"), "{out}");
    let log = p.logged();
    assert!(
        log.matches("new-session -d -s mx-worker").count() >= 2,
        "{log}"
    );
}

#[test]
fn restart_reuses_the_accent_folded_session() {
    // `café` folds to the plain session `mx-cafe`; a restart must reuse it,
    // not hash it into a new session that orphans the conversation dir.
    let p = Project::new("restart-accent");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "café", "--task", "do it"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "restart", "café"]);
    assert!(ok, "{err}");
    let log = p.logged();
    assert!(
        log.matches("new-session -d -s mx-cafe").count() >= 2,
        "{log}"
    );
    assert!(
        !log.contains("mx-cafe-"),
        "restart hashed the session: {log}"
    );
}

/// Control is CLI-only: the launch exports the worker environment and the CLI
/// answers for any worker, including after a restart.
#[test]
fn a_worker_drives_the_cli_before_and_after_a_restart() {
    let p = Project::new("cli-only-worker");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "quiet", "--task", "x"]);
    assert!(ok, "{err}");
    let log = p.logged();
    assert!(
        log.contains("MX_AGENT quiet"),
        "the launch names the worker: {log}"
    );
    assert!(log.contains("MX_WORKER quiet"), "{log}");

    let env = [("MX_AGENT", "quiet")];
    let (ok, _, err) = p.run_env(&["worker", "list"], &env);
    assert!(ok, "a worker may list: {err}");

    let (ok, _, err) = p.run(&["worker", "restart", "quiet"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(&["worker", "status", "done"], &env);
    assert!(ok, "a worker may write its own status: {err}");
}

/// A restart validates before it stops anything: an unknown option is refused
/// with the tmux log untouched and the record (and its session) still there.
#[test]
fn failed_restart_validates_before_stopping_and_keeps_the_record() {
    let p = Project::new("restart-validate");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "keep", "--task", "x"]);
    assert!(ok, "{err}");
    let before = p.logged();
    let (ok, _, err) = p.run(&["worker", "restart", "keep", "--bogus"]);
    assert!(!ok);
    assert!(err.contains("unknown restart option"), "{err}");
    assert_eq!(before, p.logged(), "a failed restart touched tmux");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"keep\""), "{json}");
    // The refused restart rewrote nothing: the record still carries its task.
    assert!(json.contains("\"task\":\"x\""), "{json}");
    let sessions = p.fake_sessions();
    assert!(sessions.contains("mx-keep"), "{sessions}");
}

/// The on-disk record of a spawned worker (its file stem is a slug
/// plus a hash, never just the worker name), located by content.
fn spawned_record_text(dir: &Path, name: &str) -> String {
    let needle = format!("\"name\": \"{name}\"");
    for entry in fs::read_dir(state_dir(dir).join("workers"))
        .unwrap()
        .flatten()
    {
        let text = fs::read_to_string(entry.path()).unwrap_or_default();
        if text.contains(&needle) {
            return text;
        }
    }
    panic!("no record file for `{name}` under {}", dir.display());
}

/// LC-03: the same preflight promise covers the driver's spawn plan.
/// OMP's plan creates its per-session conversation directory; putting
/// a regular file where that directory belongs makes `spawn_plan`
/// fail, and the restart must stop there with the harness alive.
#[test]
fn restart_spawn_plan_failure_leaves_the_live_harness_running() {
    let p = Project::new("restart-preflight-plan");
    write_omp_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "keep", "--task", "x"]);
    assert!(ok, "{err}");
    let record_before = spawned_record_text(&p.dir, "keep");
    let session_dir = state_dir(&p.dir).join("omp/sessions/mx-keep");
    fs::remove_dir_all(&session_dir).unwrap();
    fs::write(&session_dir, "not a directory").unwrap();
    let before = p.logged();

    let (ok, _, err) = p.run(&["worker", "restart", "keep"]);
    assert!(!ok, "restart with an uncreatable spawn plan must fail");
    assert!(err.contains("cannot create OMP session directory"), "{err}");
    let after = p.logged();
    let new_lines = &after[before.len()..];
    assert!(
        !new_lines.contains("kill-session"),
        "a spawn-plan failure stopped the live harness: {new_lines}"
    );
    let sessions = p.fake_sessions();
    assert!(sessions.contains("mx-keep"), "{sessions}");
    assert_eq!(
        record_before,
        spawned_record_text(&p.dir, "keep"),
        "a spawn-plan failure rewrote the record"
    );
}

/// LC-03 residual: tmux itself refusing the new session is the one
/// relaunch failure preflight cannot prevent — the old session is
/// already stopped by then. That failure must say so (never "left
/// running"), keep the tmux error as the primary message, and restore
/// the previous record into the free slot.
#[test]
fn restart_new_session_failure_says_the_old_harness_was_stopped() {
    let p = Project::new("restart-postkill");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "worker", "--task", "do it"]);
    assert!(ok, "{err}");
    let record_before = spawned_record_text(&p.dir, "worker");

    let (ok, _, err) = p.run_env(
        &["worker", "restart", "worker"],
        &[("MX_FAKE_NEW_SESSION_FAIL", "1")],
    );
    assert!(!ok, "a refused new session must fail the restart");
    assert!(err.contains("new-session failed"), "{err}");
    assert!(
        err.contains("already been stopped before the relaunch failed"),
        "the error must say the old harness is not running: {err}"
    );
    assert!(
        err.contains("old harness is not running"),
        "the error must not claim the old harness survived: {err}"
    );
    let sessions = p.fake_sessions();
    assert!(
        !sessions.contains("mx-worker"),
        "the stopped old session must stay stopped: {sessions}"
    );
    let restored = spawned_record_text(&p.dir, "worker");
    assert_eq!(
        restored, record_before,
        "the previous record was not restored"
    );
}

/// A restart closes the session, so it has the rule of a kill: descendants only.
/// Restarting the session one runs in would also end the restart half way.
#[test]
fn restart_by_a_worker_reaches_only_its_descendants() {
    let p = Project::new("restart-rights");
    family(&p, "running");
    p.fake_bin("omp");
    let restart = |caller: &str, name: &str| {
        p.run_env(&["worker", "restart", name], &[("MX_WORKER", caller)])
    };
    for (caller, name) in [
        ("lead", "lead"),
        ("lead", "other"),
        ("mid", "lead"),
        ("ghost", "other"),
    ] {
        let (ok, out, err) = restart(caller, name);
        assert!(!ok, "{caller} restarted {name}: {out}");
        let refusal = format!("refusing to restart `{name}`");
        assert!(err.contains(&refusal), "{err}");
        assert!(!p.logged().contains("kill-session"), "{}", p.logged());
    }
    let (ok, _, err) = restart("lead", "leaf");
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "restart", "other"]);
    assert!(ok, "the user may restart any worker: {err}");
}

/// A status channel a previous incarnation of a name left behind is stale the
/// moment the name is free again: `spawn` must clear it, or the next refresh
/// merges the old report into the new record. The channel's timestamp can tie
/// with (or lead) the record it would overwrite, which is exactly the case the
/// merge applies, and a restarted worker then reads `done` while it runs.
#[test]
fn restart_clears_a_leftover_status_channel() {
    let p = Project::new("restart-stale-channel");
    write_config(&p.dir);
    spawn_one(&p, "stale");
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
    // The report the earlier incarnation wrote, stamped past the record.
    fs::write(&channel, "done\n9999999999\n").unwrap();

    let (ok, _, err) = p.run(&["worker", "restart", "stale"]);
    assert!(ok, "{err}");
    assert!(
        !channel.exists(),
        "restart left the stale channel for the next refresh to merge"
    );

    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let stale = json.split("\"name\":\"stale\"").nth(1).unwrap();
    assert!(
        !stale.contains("\"status\":\"done\""),
        "the stale report was merged into the new record: {stale}"
    );
}
