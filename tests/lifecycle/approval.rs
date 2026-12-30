use crate::common::*;
use crate::helpers::{tst02_add_general_config, tst02_listed_statuses, tst02_sidecar};
use std::fs;

/// `--approve` records the request and stops: no tmux session, no harness, and
/// an inbox that stays unconsumed. Only `mx worker approve` launches it, and it
/// launches with the parent the request recorded, not the approver's.
#[test]
fn a_pending_worker_starts_only_after_approval() {
    let p = Project::new("approve");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "migrate",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("pending approval"), "{out}");
    // No session was created: the fake tmux log is the contract.
    assert!(!p.logged().contains("new-session"), "{}", p.logged());
    let (_, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"pending\""), "{json} {err}");

    let (ok, out, err) = p.run(&["worker", "approve", "migrate"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx-migrate"), "{out}");
    assert!(p.logged().contains("new-session"), "{}", p.logged());
    let (_, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"running\""), "{json} {err}");
    // Approving twice is a mistake, not a second launch.
    let (ok, _, err) = p.run(&["worker", "approve", "migrate"]);
    assert!(!ok, "a running worker cannot be approved again");
    assert!(err.contains("only a pending worker"), "{err}");
}

/// Approving a worker whose harness exits immediately must not lose the
/// request: the pending record is put back, so the operator can fix the
/// harness and approve again instead of re-spawning from scratch.
#[test]
fn approve_that_fails_to_launch_keeps_the_pending_record() {
    let p = Project::new("approve-fail");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "migrate",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    // The launch fails because the harness pane is dead on arrival.
    let dead = [("MX_FAKE_PANE_DEAD", "1")];
    let (ok, _, err) = p.run_env(&["worker", "approve", "migrate"], &dead);
    assert!(!ok, "approving a harness that exits immediately must fail");
    assert!(err.contains("harness exited immediately"), "{err}");
    // The request survives as pending: the record was restored, not dropped.
    let (_, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"migrate\""), "{json} {err}");
    assert!(json.contains("\"status\":\"pending\""), "{json} {err}");
}

/// A denied request keeps its record: the audit question is who asked and why
/// it was refused, and `denied` is terminal so `wait` does not block on it.
#[test]
fn a_denied_worker_keeps_its_record_and_never_starts() {
    let p = Project::new("deny");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "migrate",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "deny", "migrate", "freeze"]);
    assert!(ok, "{err}");
    assert!(out.contains("denied"), "{out}");
    assert!(!p.logged().contains("new-session"), "{}", p.logged());
    let (_, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"denied\""), "{json} {err}");
    // The deadline is enforced by the refresh, not by a human: a request past
    // its --approve-timeout is denied on the next pass.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "later",
        "--approve",
        "--approve-timeout",
        "1",
        "--task",
        "y",
    ]);
    assert!(ok, "{err}");
    std::thread::sleep(std::time::Duration::from_secs(2));
    let (ok, _, err) = p.run(&["worker", "list"]);
    assert!(ok, "{err}");
    let (_, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"denied\""), "{json} {err}");
}

/// `--approve-timeout 18446744073709551615` used to panic on
/// `now_secs() + timeout`; the dist profile aborts on panic. The deadline now
/// saturates: past `u64::MAX` the approval simply never times out.
#[test]
fn an_approve_timeout_past_u64_max_does_not_panic() {
    let p = Project::new("approve-timeout-overflow");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "t",
        "--task",
        "x",
        "--approve",
        "--approve-timeout",
        "18446744073709551615",
    ]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"t\""), "{json}");
    assert!(json.contains("pending"), "{json}");
}

/// TST-02c — `deny` of a non-pending worker is refused (approve.rs:70-76,
/// the untested twin of the approve guard at :20-26). Covers a live
/// `running` worker, a terminal `done` worker, and re-denying an already
/// `denied` record; statuses are untouched. GREEN today.
#[test]
fn tst02_deny_refuses_a_worker_who_is_not_pending() {
    let p = Project::new("tst02-deny-nonpending");
    write_config(&p.dir);
    spawn_one(&p, "denyrun");
    spawn_one(&p, "denydone");
    let (ok, _, err) = p.run(&["worker", "status", "denydone", "done"]);
    assert!(ok, "{err}");

    for name in ["denyrun", "denydone"] {
        let (ok, _, err) = p.run(&["worker", "deny", name, "too late"]);
        assert!(!ok, "deny of non-pending {name} must be refused");
        assert!(err.contains("only a pending worker can be denied"), "{err}");
    }
    assert_eq!(
        tst02_listed_statuses(&p, &["denyrun", "denydone"]),
        ["running".to_string(), "done".to_string()]
    );

    // Re-denying a denied record is the same refusal, not a second deny.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "denyagain",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "deny", "denyagain", "no"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "deny", "denyagain", "again"]);
    assert!(!ok, "a denied worker cannot be denied again");
    assert!(err.contains("only a pending worker can be denied"), "{err}");
    assert_eq!(
        tst02_listed_statuses(&p, &["denyagain"]),
        ["denied".to_string()]
    );
}

/// TST-02c — a successful approve removes the deadline sidecar
/// (approve.rs:48). File assertion, not just status. GREEN today.
#[test]
fn tst02_approve_removes_the_deadline_sidecar() {
    let p = Project::new("tst02-approve-sidecar");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "sideok",
        "--approve",
        "--approve-timeout",
        "3600",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "sideok");
    let deadline: u64 = fs::read_to_string(&sidecar)
        .expect("pending spawn with a timeout writes the sidecar")
        .trim()
        .parse()
        .expect("sidecar holds one decimal deadline");
    assert!(deadline > epoch_secs(), "deadline {deadline} already past");

    let (ok, _, err) = p.run(&["worker", "approve", "sideok"]);
    assert!(ok, "{err}");
    assert!(
        !sidecar.exists(),
        "approve left the deadline sidecar behind"
    );
    assert_eq!(
        tst02_listed_statuses(&p, &["sideok"]),
        ["running".to_string()]
    );
}

/// TST-02c — deny removes the deadline sidecar (approve.rs:84).
/// GREEN today.
#[test]
fn tst02_deny_removes_the_deadline_sidecar() {
    let p = Project::new("tst02-deny-sidecar");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "sideno",
        "--approve",
        "--approve-timeout",
        "3600",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "sideno");
    assert!(sidecar.exists(), "pending spawn must write the sidecar");

    let (ok, _, err) = p.run(&["worker", "deny", "sideno", "no"]);
    assert!(ok, "{err}");
    assert!(!sidecar.exists(), "deny left the deadline sidecar behind");
    assert_eq!(
        tst02_listed_statuses(&p, &["sideno"]),
        ["denied".to_string()]
    );
}

/// TST-02c — an approve that fails to launch restores the deadline
/// sidecar byte-for-byte, alongside the pending record (approve.rs:46
/// capture, :55 restore). The record half is already pinned by
/// `approve_that_fails_to_launch_keeps_the_pending_record`; the sidecar
/// half was not. GREEN today.
#[test]
fn tst02_failed_approve_restores_the_deadline_sidecar() {
    let p = Project::new("tst02-approve-fail-sidecar");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "sidefail",
        "--approve",
        "--approve-timeout",
        "3600",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "sidefail");
    let original = fs::read_to_string(&sidecar).expect("sidecar written at spawn");

    let dead = [("MX_FAKE_PANE_DEAD", "1")];
    let (ok, _, err) = p.run_env(&["worker", "approve", "sidefail"], &dead);
    assert!(!ok, "approve of an instantly-exiting harness must fail");
    assert!(err.contains("harness exited immediately"), "{err}");

    assert_eq!(
        fs::read_to_string(&sidecar).expect("failed approve restores the sidecar"),
        original,
        "restored sidecar differs from the spawn-time deadline"
    );
    assert_eq!(
        tst02_listed_statuses(&p, &["sidefail"]),
        ["pending".to_string()]
    );
}

/// TST-02c — sweep fallback with no sidecar: approve.rs:134-137 derives
/// the deadline from `updated + general.approve_timeout_secs` when the
/// sidecar is absent. Expired fallback denies (and the sidecar stays
/// absent); a future fallback keeps the request pending. The valid-
/// sidecar path is already pinned by `a_denied_worker_keeps_its_record…`.
/// GREEN today.
#[test]
fn tst02_sweep_uses_the_config_fallback_when_the_sidecar_is_absent() {
    // Expired fallback: 1 s, deleted sidecar, wait past `updated + 1`.
    let p = Project::new("tst02-sweep-fallback-expired");
    write_config(&p.dir);
    tst02_add_general_config(&p, "approve_timeout_secs = 1");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "fallbackgone",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "fallbackgone");
    assert!(sidecar.exists(), "config timeout writes a sidecar at spawn");
    fs::remove_file(&sidecar).unwrap();
    assert!(!sidecar.exists());
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(
        tst02_listed_statuses(&p, &["fallbackgone"]),
        ["denied".to_string()],
        "config fallback must deny once updated+fallback has passed"
    );
    assert!(
        !sidecar.exists(),
        "sweep deny must not recreate the sidecar"
    );

    // Future fallback: 3600 s, deleted sidecar, request stays pending.
    let p = Project::new("tst02-sweep-fallback-future");
    write_config(&p.dir);
    tst02_add_general_config(&p, "approve_timeout_secs = 3600");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "fallbackkept",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "fallbackkept");
    fs::remove_file(&sidecar).unwrap();
    assert_eq!(
        tst02_listed_statuses(&p, &["fallbackkept"]),
        ["pending".to_string()],
        "a future config fallback must not deny early"
    );
    assert!(!sidecar.exists());
}

/// TST-02c — a malformed sidecar parses as absent (approve.rs:113-117),
/// so the sweep falls back to the config exactly like a missing file:
/// expired fallback denies and removes the malformed sidecar (:161);
/// with no config fallback (`fallback == 0`, :136) the request is left
/// pending however malformed the bytes. GREEN today.
#[test]
fn tst02_sweep_treats_a_malformed_sidecar_as_absent() {
    let p = Project::new("tst02-sweep-malformed-expired");
    write_config(&p.dir);
    tst02_add_general_config(&p, "approve_timeout_secs = 1");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "malformedgone",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "malformedgone");
    fs::write(&sidecar, "not-a-deadline\n").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(
        tst02_listed_statuses(&p, &["malformedgone"]),
        ["denied".to_string()],
        "malformed sidecar must fall back to the expired config deadline"
    );
    assert!(
        !sidecar.exists(),
        "sweep deny removes the malformed sidecar"
    );

    let p = Project::new("tst02-sweep-malformed-nofallback");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "malformedkept",
        "--approve",
        "--approve-timeout",
        "3600",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "malformedkept");
    fs::write(&sidecar, "still-not-a-number").unwrap();
    assert_eq!(
        tst02_listed_statuses(&p, &["malformedkept"]),
        ["pending".to_string()],
        "malformed sidecar with no config fallback must not deny"
    );
}

/// A deadline without a pending request used to be parsed, stored and never
/// read: the caller asked for an expiry and got a worker that can never expire.
/// An explicit `0` is "wait forever", which is what the config page documents,
/// and it is not the same request as leaving the flag out.
#[test]
fn approve_timeout_is_refused_unless_the_spawn_waits_for_approval() {
    let p = Project::new("approve-timeout");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "now",
        "--approve-timeout",
        "5",
        "--task",
        "x",
    ]);
    assert!(!ok, "a deadline with nothing to expire must be refused");
    assert!(err.contains("--approve-timeout only applies"), "{err}");

    // With --approve the deadline is written, and an explicit 0 saturates to
    // "never" instead of falling back to the config value.
    let (ok, out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "later",
        "--approve",
        "--approve-timeout",
        "0",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("pending approval"), "{out}");
    let deadline = fs::read_to_string(state_dir(&p.dir).join("approvals/later")).unwrap();
    assert_eq!(deadline.trim(), u64::MAX.to_string(), "{deadline}");
}
