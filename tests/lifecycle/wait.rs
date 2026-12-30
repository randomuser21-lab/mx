use crate::common::*;
use crate::helpers::{tst02_add_general_config, tst02_disk_status};
use std::fs;

/// CLI-04: `mx worker wait` exits non-zero when it times out with a worker
/// still running, and zero once that worker has actually finished.
#[test]
fn wait_timeout_exits_nonzero_and_a_finished_wait_exits_zero() {
    let p = Project::new("wait-exit");
    write_config(&p.dir);
    spawn_one(&p, "slow");
    let (ok, out, err) = p.run(&["worker", "wait", "slow", "--timeout", "1"]);
    assert!(!ok, "a timed-out wait must exit non-zero: {err}\\n{out}");
    assert!(out.contains("pending: slow"), "{out}");
    assert!(out.contains("slow=running"), "{out}");

    let (ok, _, err) = p.run(&["worker", "status", "slow", "done"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "wait", "slow", "--timeout", "5"]);
    assert!(ok, "{err}\\n{out}");
    assert!(out.contains("finished: slow"), "{out}");
}

/// The grace period must expire: a typo fails after ~2s, not after the
/// whole timeout, and a name that appears while waiting succeeds.
#[test]
fn wait_rejects_a_typo_quickly_and_tolerates_a_late_spawn() {
    let p = Project::new("wait-grace");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "known", "--task", "x"]);
    assert!(ok, "{err}");
    let started = std::time::Instant::now();
    let (ok, _, err) = p.run(&["worker", "wait", "typo", "--timeout", "30"]);
    assert!(!ok);
    assert!(err.contains("unknown worker"), "{err}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "typo took {:?}",
        started.elapsed()
    );
    // A worker spawned while the wait is running is accepted. The delay is
    // derived from the grace period the wait itself uses (a fraction of it,
    // so the record lands strictly inside the window) rather than a number
    // that has to be kept in sync with src/worker.rs by hand.
    let dir = p.dir.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(UNKNOWN_NAME_GRACE_SECS) / 3);
        append_fake_session(&dir, "mx-late");
        let mut record = state_dir(&dir).join("workers/late-0000000000000000.json");
        if let Ok(entries) = state_dir(&dir).join("workers").read_dir() {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with("late") {
                    record = entry.path();
                }
            }
        }
        std::fs::write(
            &record,
            r#"{"name":"late","harness":"claude","task":"x","dir":"/tmp","session":"mx-late","version":1,"created":1,"updated":1,"status":"waiting","orchestrator":"","parent":"","depth":0,"socket":""}"#,
        )
        .unwrap();
    });
    let (ok, out, err) = p.run(&["worker", "wait", "late", "--timeout", "20"]);
    handle.join().unwrap();
    // CLI-04: the late worker is still `waiting` at the deadline, so the
    // wait now exits non-zero -- but the pin of this test is unchanged:
    // the name appeared in time, so the error must not blame it unknown.
    assert!(!ok, "a timed-out wait must exit non-zero: {err}\n{out}");
    assert!(!err.contains("unknown worker"), "{err}");
    assert!(out.contains("late"), "{out}");
}

/// `wait --idle` is a quiet period that starts when the wait starts, not a
/// report on how quiet the pane already was. A pane whose activity stamp is
/// older than the settle window (so its quiet began before the wait) must
/// still be held for the whole window before it reads `(idle)`: the stamp fast
/// path can see that age, but only the wait's own clock may end it.
#[test]
fn wait_idle_waits_a_full_quiet_period_after_it_starts() {
    let p = Project::new("wait-idle-window");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "quiet", "--task", "x"]);
    assert!(ok, "{err}");
    // Already quiet long before the wait: the activity stamp is far past the
    // settle window, so only the post-wait quiet period can end this wait.
    let old = (epoch_secs() - 600).to_string();
    let started = std::time::Instant::now();
    let (ok, out, err) = p.run_env(
        &["worker", "wait", "quiet", "--idle", "--timeout", "30"],
        &[("MX_FAKE_ACTIVITY", &old)],
    );
    let elapsed = started.elapsed();
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("quiet (idle)=running"), "{out}");
    assert!(out.contains("finished: none"), "{out}");
    assert!(out.contains("pending: quiet"), "{out}");
    // Six seconds of quiet observed after the wait began, not an instant
    // settle on pre-existing quiet. The upper bound leaves room for a loaded
    // machine without letting a regression to the old hash cadence pass.
    assert!(
        elapsed >= std::time::Duration::from_secs(5),
        "pre-existing quiet settled after {elapsed:?}, before a quiet period elapsed"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(20),
        "the quiet period took {elapsed:?}"
    );
}

/// A vanished session is finished, not a quiet success with a `running` label.
#[test]
fn wait_reports_an_exited_worker_as_finished() {
    let p = Project::new("wait-exited");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "gone", "--task", "x"]);
    assert!(ok, "{err}");
    p.set_fake_sessions("");
    let (ok, out, err) = p.run(&["worker", "wait", "gone", "--timeout", "2"]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("gone=exited"), "{out}");
    assert!(out.contains("finished: gone"), "{out}");
    assert!(!out.contains("gone=running"), "{out}");
}

/// LC-05: a `pending` worker has no session, and `wait` used to exclude
/// it for exactly that reason - reporting "finished: none. pending: none"
/// over `statuses: name=pending`. It must now block until its timeout (or
/// a decision) and report the worker in a dedicated pending-approval
/// section, never as finished.
#[test]
fn wait_reports_a_pending_worker_as_pending_approval_not_finished() {
    let p = Project::new("wait-pending");
    write_config(&p.dir);
    let (ok, _out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "migrate",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let started = std::time::Instant::now();
    let (ok, out, err) = p.run(&["worker", "wait", "migrate", "--timeout", "2"]);
    let elapsed = started.elapsed();
    // CLI-04: the wait reached its deadline over an undecided worker, so
    // the exit code is non-zero even though the report was produced.
    assert!(!ok, "a timed-out wait must exit non-zero: {err}\n{out}");
    assert!(out.contains("finished: none"), "{out}");
    assert!(out.contains("pending: migrate"), "{out}");
    assert!(out.contains("pending_approval: migrate"), "{out}");
    assert!(out.contains("migrate=pending"), "{out}");
    assert!(!out.contains("finished: migrate"), "{out}");
    assert!(
        elapsed >= std::time::Duration::from_secs(2),
        "wait returned before its timeout over an undecided worker: {elapsed:?}"
    );
    assert!(elapsed < std::time::Duration::from_secs(15), "{elapsed:?}");
}

/// LC-05 sweep path: `wait` loads the config, so an expired approval is
/// swept to `denied` during the wait and reported finished - instead of
/// the old `cfg = None` pass that never swept and misreported the worker.
#[test]
fn wait_sweeps_an_expired_pending_worker_to_denied() {
    let p = Project::new("wait-pending-sweep");
    write_config(&p.dir);
    let (ok, _out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "laterx",
        "--approve",
        "--approve-timeout",
        "1",
        "--task",
        "y",
    ]);
    assert!(ok, "{err}");
    std::thread::sleep(std::time::Duration::from_secs(2));
    let started = std::time::Instant::now();
    let (ok, out, err) = p.run(&["worker", "wait", "laterx", "--timeout", "10"]);
    let elapsed = started.elapsed();
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("finished: laterx"), "{out}");
    assert!(out.contains("pending_approval: none"), "{out}");
    assert!(!out.contains("laterx=pending"), "{out}");
    // The report above proves the sweep ended the wait (`finished: laterx` and
    // no `pending_approval`), which is the point of the test. The bound only
    // catches "it never polled at all", so it is a fraction of the timeout
    // rather than a stopwatch: an equality bound on a 10 s timeout was a race
    // against the machine, not against the code.
    assert!(
        elapsed < std::time::Duration::from_secs(7),
        "the sweep should end the wait early, not at the deadline: {elapsed:?}"
    );
}

/// LC-05 decision path: a wait blocked on a pending worker unblocks when
/// the worker is denied - the denial lands as `finished`, the
/// pending-approval section empties, and the wait returns long before
/// its timeout instead of sitting out the whole deadline.
#[test]
fn wait_unblocks_when_a_pending_worker_is_denied() {
    let p = Project::new("wait-pending-deny");
    write_config(&p.dir);
    let (ok, _out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "migrate",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let dir = p.dir.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let out = mx_command(&dir, &["worker", "deny", "migrate"])
            .output()
            .unwrap();
        assert!(out.status.success(), "deny failed in helper thread");
    });
    let started = std::time::Instant::now();
    let (ok, out, err) = p.run(&["worker", "wait", "migrate", "--timeout", "30"]);
    let elapsed = started.elapsed();
    handle.join().unwrap();
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("finished: migrate"), "{out}");
    assert!(out.contains("pending_approval: none"), "{out}");
    assert!(
        elapsed < std::time::Duration::from_secs(20),
        "wait did not unblock at deny (timeout is 30 s): {elapsed:?}"
    );
}

/// LC-05 decision path, approve side: approval launches the worker
/// (`pending -> running` by birth), and once it reports `done` the wait
/// that was blocked on the pending record joins it as finished.
#[test]
fn wait_unblocks_when_a_pending_worker_is_approved_and_finishes() {
    let p = Project::new("wait-pending-approve");
    write_config(&p.dir);
    let (ok, _out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "migrate",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let dir = p.dir.clone();
    let handle = std::thread::spawn(move || {
        let run_mx = |args: &[&str]| {
            let out = mx_command(&dir, args).output().unwrap();
            assert!(
                out.status.success(),
                "helper {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        std::thread::sleep(std::time::Duration::from_secs(1));
        run_mx(&["worker", "approve", "migrate"]);
        std::thread::sleep(std::time::Duration::from_secs(1));
        run_mx(&["worker", "status", "migrate", "done"]);
    });
    let started = std::time::Instant::now();
    let (ok, out, err) = p.run(&["worker", "wait", "migrate", "--timeout", "30"]);
    let elapsed = started.elapsed();
    handle.join().unwrap();
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("finished: migrate"), "{out}");
    assert!(out.contains("pending_approval: none"), "{out}");
    assert!(
        elapsed < std::time::Duration::from_secs(20),
        "wait did not unblock at approve+done (timeout is 30 s): {elapsed:?}"
    );
}

/// A pane that writes nothing is captured once however long `wait` looks at it,
/// and the pane of a worker that `wait` was not asked about never.
#[test]
fn a_wait_reads_a_quiet_pane_once_and_only_when_asked_about() {
    let p = Project::new("wait-quiet");
    write_config(&p.dir);
    spawn_one(&p, "asked");
    spawn_one(&p, "other");
    let before = p.logged().matches("capture-pane").count();
    let old = (epoch_secs() - 600).to_string();
    let (ok, out, err) = p.run_env(
        &["worker", "wait", "asked", "--timeout", "2"],
        &[("MX_FAKE_ACTIVITY", &old)],
    );
    assert!(!ok, "{err}");
    assert!(out.contains("asked (stalled"), "{out}");
    let log = p.logged();
    let captures: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("capture-pane"))
        .skip(before)
        .collect();
    assert_eq!(captures.len(), 1, "{captures:?}");
    assert!(captures[0].contains("=mx-asked:"), "{captures:?}");
}

fn wait_on_a_failed_turn(tag: &str, envs: &[(&str, &str)]) -> (Project, bool, String) {
    let p = Project::new(tag);
    write_config(&p.dir);
    tst02_add_general_config(&p, "turn_retry_max = 1\nturn_retry_backoff_ms = 1");
    spawn_one(&p, "kid");
    let (ok, out, err) = p.run_env(&["worker", "wait", "kid", "--timeout", "4"], envs);
    assert!(err.is_empty() || err.contains("turn failed"), "{err}");
    (p, ok, out)
}

/// A failed turn on a frozen screen spends the retry budget, and `wait` holds
/// until it is spent. The `error` is only mx's guess, so the worker's own
/// result replaces it; the result itself is final again.
#[test]
fn a_frozen_failed_turn_becomes_an_error_the_worker_can_override() {
    let (p, ok, out) =
        wait_on_a_failed_turn("turn-frozen", &[("MX_FAKE_PANE", "turn failed: 503")]);
    assert!(ok, "{out}");
    assert!(out.contains("finished: kid."), "{out}");
    assert_eq!(tst02_disk_status(&p, "kid"), "error");

    let submit = |flag: &str| {
        p.run(&["worker", "submit-result", "kid", flag, "--summary", "end"])
            .2
    };
    let err = submit("--fail");
    assert!(!err.contains("refused"), "{err}");
    let err = submit("--ok");
    assert!(err.contains("refused"), "a reported error is final: {err}");
}

/// The words of a past failure stay on the screen of a worker that recovered.
/// Its screen moves, so it is never condemned and `wait` keeps waiting.
#[test]
fn a_failed_turn_on_a_moving_screen_condemns_nobody() {
    let (p, ok, out) = wait_on_a_failed_turn(
        "turn-moving",
        &[
            ("MX_FAKE_PANE", "turn failed: 503"),
            ("MX_FAKE_PANE_MOVES", "1"),
        ],
    );
    assert!(!ok, "the wait must reach its timeout: {out}");
    assert!(out.contains("pending: kid."), "{out}");
    assert_eq!(tst02_disk_status(&p, "kid"), "running");
}

/// TST-02c — `wait` on a `denied` worker finishes promptly (denied is
/// finished, identity.rs:64-70): it returns in far less than its timeout
/// with the worker under `finished:`, never burning the whole wait on a
/// request that will never run. GREEN today.
#[test]
fn tst02_wait_on_a_denied_worker_finishes_promptly() {
    let p = Project::new("tst02-wait-denied");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "waitdenied",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    // An empty fake-server state file: a pending spawn never calls
    // `new-session`, so without this the fake has no state file at all and
    // its `list-panes -a` loop fails instead of reporting an empty server.
    fs::write(p.dir.join("sessions"), "").unwrap();
    let (ok, _, err) = p.run(&["worker", "deny", "waitdenied", "no"]);
    assert!(ok, "{err}");

    let started = std::time::Instant::now();
    let (ok, out, err) = p.run(&["worker", "wait", "waitdenied", "--timeout", "15"]);
    let elapsed = started.elapsed();
    assert!(ok, "{err}\n{out}");
    assert!(
        elapsed < std::time::Duration::from_secs(12),
        "wait on denied took {elapsed:?} of a 15 s timeout: {out}"
    );
    assert!(out.contains("finished: waitdenied"), "{out}");
    assert!(out.contains("waitdenied=denied"), "{out}");
    assert!(out.contains("pending: none"), "{out}");
}

/// TST-02c — `wait` on a `pending` (approval) worker must not return
/// early: it stays blocked while the request awaits a decision, then
/// unblocks when an approve lands mid-wait. The final report must not
/// read `=pending` any more.
///
/// RED today (LC-05 target, wait.rs:115 calls refresh with `cfg = None`
/// and :163-180 counts only live panes as pending, so a session-less
/// `pending` record exits the loop on the first tick with the misleading
/// `finished: none pending: none … =pending`). Green when LC-05 makes
/// wait approval-aware: whether it then returns at the approve itself
/// (status `running`) or tracks the approved worker to completion
/// (status `done`, driven right after the approve below) is accepted —
/// the pin is "no premature return, unblocks after mid-wait approval".
#[test]
fn tst02_wait_on_pending_blocks_until_mid_wait_approval() {
    let p = Project::new("tst02-wait-pending-midwait");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "waitpending",
        "--approve",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    // Empty fake-server state file, as in the denied-wait test above: the
    // wait loop must reach the pending logic, not a fake transport error.
    fs::write(p.dir.join("sessions"), "").unwrap();

    let mut child = p.start(&["worker", "wait", "waitpending", "--timeout", "20"]);
    // Give the wait several ticks: a correct wait is still blocked on the
    // undecided request; today's wait has already exited by now.
    std::thread::sleep(std::time::Duration::from_secs(2));
    let alive_before_approve = child.try_wait().unwrap().is_none();

    let (ok, _, err) = p.run(&["worker", "approve", "waitpending"]);
    assert!(ok, "mid-wait approve failed: {err}");
    // Drive the approved worker to a reported status so a wait that
    // tracks execution (rather than returning at the approve) finishes.
    let (ok, _, err) = p.run(&["worker", "status", "waitpending", "done"]);
    assert!(ok, "{err}");

    let collecting = std::time::Instant::now();
    let output = child.wait_with_output().unwrap();
    let collect_elapsed = collecting.elapsed();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err_out = String::from_utf8_lossy(&output.stderr).to_string();

    assert!(
        alive_before_approve,
        "wait returned before the mid-wait approve (LC-05): status={} out={out} err={err_out}",
        output.status
    );
    assert!(output.status.success(), "{err_out}\n{out}");
    assert!(
        collect_elapsed < std::time::Duration::from_secs(10),
        "wait did not unblock promptly after the approve: {out}"
    );
    assert!(
        !out.contains("waitpending=pending"),
        "final report still reads pending after approval: {out}"
    );
    assert!(
        out.contains("waitpending=running") || out.contains("waitpending=done"),
        "final report does not show the approved worker past pending: {out}"
    );
}

/// `mx worker wait --json` carries the verdict the prose report buries.
#[test]
fn wait_json_carries_the_structured_verdict() {
    let p = Project::new("wait-json");
    write_config(&p.dir);
    spawn_one(&p, "slow");
    let (ok, out, err) = p.run(&["worker", "wait", "slow", "--json", "--timeout", "1"]);
    assert!(!ok, "a timed-out wait exits 1");
    assert!(out.trim_start().starts_with('{'), "{out}");
    assert!(out.contains("\"timed_out\":true"), "{out} {err}");
    assert!(out.contains("\"report\":\""), "{out}");
    assert!(out.contains("\"disappeared\":[]"), "{out}");
}
