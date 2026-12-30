use crate::common::*;
use crate::helpers::{family, has_record, tst02_disk_status, tst02_sidecar};
use std::fs;

#[test]
fn kill_without_forget_keeps_the_record_and_forget_removes_it() {
    let p = Project::new("forget");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "gone", "--task", "x"]);
    assert!(ok, "{err}");

    let (ok, _, err) = p.run(&["kill", "gone"]);
    assert!(ok, "{err}");
    let (_, out, _) = p.run(&["list", "--json"]);
    assert!(out.contains("\"name\":\"gone\""));
    assert!(out.contains("\"status\":\"killed\""));

    let (ok, _, err) = p.run(&["spawn", "--name", "gone2", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["kill", "gone2", "--forget"]);
    assert!(ok, "{err}");
    let (_, out, _) = p.run(&["list", "--json"]);
    assert!(!out.contains("\"name\":\"gone2\""));
    assert!(!state_dir(&p.dir)
        .join("workers")
        .read_dir()
        .unwrap()
        .any(|e| {
            e.ok()
                .and_then(|e| e.file_name().to_str().map(|s| s.starts_with("gone2")))
                .unwrap_or(false)
        }));
}

#[test]
fn deleting_a_parent_deletes_its_children() {
    let p = Project::new("cascade");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    for (name, parent) in [("child", "lead"), ("grand", "child")] {
        let (ok, _, err) = p.run_env(
            &["worker", "spawn", "--name", name, "--task", "x"],
            &[
                ("MX_AGENT", parent),
                ("MX_PROJECT", p.dir.to_str().unwrap()),
            ],
        );
        assert!(ok, "{err}");
    }
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert_ne!(json, "");
    let (ok, _, err) = p.run(&["worker", "kill", "lead", "--forget"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"lead\""), "{json}");
    assert!(!json.contains("\"name\":\"child\""), "{json}");
    assert!(!json.contains("\"name\":\"grand\""), "{json}");
}

#[test]
fn forget_removes_a_record_whose_filename_was_renamed() {
    let p = Project::new("renamed");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "legacy", "--task", "x"]);
    assert!(ok, "{err}");
    let dir = state_dir(&p.dir).join("workers");
    let original = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_str().unwrap().starts_with("legacy"))
        .unwrap()
        .path();
    std::fs::rename(&original, dir.join("unrelated-name.json")).unwrap();

    let (ok, _, err) = p.run(&["kill", "legacy", "--forget"]);
    assert!(ok, "{err}");
    assert!(!dir.join("unrelated-name.json").exists());
}

#[test]
fn kill_flag_before_the_name_still_forgets() {
    let p = Project::new("forget-order");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "ghost", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "kill", "--forget", "ghost"]);
    assert!(ok, "{err}");
    let (_, out, _) = p.run(&["worker", "list", "--json"]);
    assert!(!out.contains("\"name\":\"ghost\""), "{out}");
    assert!(
        !state_dir(&p.dir)
            .join("workers")
            .read_dir()
            .unwrap()
            .any(|e| e
                .ok()
                .and_then(|e| e.file_name().to_str().map(|s| s.starts_with("ghost")))
                .unwrap_or(false)),
        "the record file survived"
    );
}

/// LC-08: forgetting a worker whose record file is corrupt must fail
/// *before* anything is removed -- no lying `Ok`, the corrupt record stays
/// for a human to fix, and the tmux session is still there.
#[test]
fn forget_on_a_corrupt_record_errors_before_removing_anything() {
    let p = Project::new("forget-corrupt");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "broken", "--task", "x"]);
    assert!(ok, "{err}");
    let record = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .expect("spawn must write a record");
    fs::write(&record, "{not json").unwrap();

    let (ok, out, err) = p.run(&["worker", "kill", "broken", "--forget"]);
    assert!(!ok, "forget over a corrupt record must fail: {out} {err}");
    assert!(err.contains("corrupt"), "{err}");
    assert!(
        !out.contains("removed"),
        "a lying success was printed: {out}"
    );
    // Neither the record nor the session was touched.
    assert_eq!(fs::read_to_string(&record).unwrap(), "{not json");
    assert!(
        p.fake_sessions().contains("mx-broken"),
        "session orphaned behind a removed record: {}",
        p.fake_sessions()
    );
}

/// LC-08: the self-kill guard also covers the missing-record forget path
/// (derived session, no record in the listing). A caller inside the
/// missing target's subtree is refused there too, also with `--force`: an
/// ancestor is never the caller's to close.
/// This exercises the guard through a recorded descendant. The caller==target
/// shape has its own test below: it reaches that arm directly, with no record
/// and `MX_WORKER` naming the worker to forget.
#[test]
fn forget_without_a_record_still_refuses_the_callers_own_session() {
    let p = Project::new("forget-self");
    write_config(&p.dir);
    for name in ["lead", "kid"] {
        let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
        assert!(ok, "{err}");
    }
    // Link kid under lead on disk first (see the prune-tree test for why
    // the env spawn cannot be relied on here), then delete lead's record
    // so only the derived-session forget path remains for it.
    let record_of = |name: &str| {
        fs::read_dir(state_dir(&p.dir).join("workers"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                fs::read_to_string(path)
                    .is_ok_and(|text| text.contains(&format!("\"name\": \"{name}\"")))
            })
            .unwrap_or_else(|| panic!("{name} record must exist"))
    };
    let kid = record_of("kid");
    let text = fs::read_to_string(&kid).unwrap();
    let text = text.replacen("\"parent\": \"\"", "\"parent\": \"lead\"", 1);
    assert!(text.contains("\"parent\": \"lead\""), "{text}");
    fs::write(&kid, text).unwrap();
    fs::remove_file(record_of("lead")).unwrap();

    let before = p.logged();
    let (ok, _, err) = p.run_env(
        &["worker", "kill", "lead", "--forget"],
        &[("MX_WORKER", "kid")],
    );
    assert!(
        !ok,
        "a descendant must not forget its ancestor's derived session"
    );
    assert!(err.contains("refusing to close `lead`"), "{err}");
    assert!(err.contains("kid"), "{err}");
    assert_eq!(p.logged(), before, "{}", p.logged());
    assert!(
        p.fake_sessions().contains("mx-lead"),
        "{}",
        p.fake_sessions()
    );

    let (ok, _, err) = p.run_env(
        &["worker", "kill", "lead", "--forget", "--force"],
        &[("MX_WORKER", "kid")],
    );
    assert!(!ok, "--force must not reach an ancestor");
    assert!(err.contains("refusing to close `lead`"), "{err}");
    assert_eq!(p.logged(), before, "{}", p.logged());
}

/// LC-08: the caller==target arm of the no-record forget path. `MX_WORKER`
/// names the worker being forgotten and no record exists for it, so the guard
/// has no listing to walk: it must refuse on the environment claim alone.
#[test]
fn forget_of_the_callers_own_session_without_a_record_is_refused() {
    let p = Project::new("forget-self-no-record");
    write_config(&p.dir);
    let before = p.logged();
    let (ok, _, err) = p.run_env(
        &["worker", "kill", "lead", "--forget"],
        &[("MX_WORKER", "lead")],
    );
    assert!(!ok, "a caller must not forget its own session");
    assert!(err.contains("refusing to close `lead`"), "{err}");
    assert_eq!(p.logged(), before, "{}", p.logged());
}

/// LC-07: submit, forget, respawn under the same name and directory -- the
/// successor's inbox is empty (no replay of the predecessor), the kept
/// outbox in `sandbox/` still holds the first life's line for inspection,
/// and only the successor's own new line comes back.
#[test]
fn submit_forget_respawn_same_name_starts_with_an_empty_inbox() {
    let p = Project::new("incarnation");
    write_config(&p.dir);
    spawn_one(&p, "phoenix");
    let (ok, out, err) = p.run(&[
        "worker",
        "submit-result",
        "phoenix",
        "--summary",
        "first life",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("phoenix done"), "{out}");
    let outbox = p.dir.join("sandbox/phoenix/OUTBOX.jsonl");
    assert!(fs::read_to_string(&outbox).unwrap().contains("first life"));

    let (ok, _, err) = p.run(&["worker", "kill", "phoenix", "--forget"]);
    assert!(ok, "{err}");
    // The forget bound the incarnation without deleting the sandbox file.
    assert!(outbox.is_file(), "forget deleted the user-visible outbox");

    spawn_one(&p, "phoenix");
    let (ok, out, err) = p.run(&["worker", "inbox", "phoenix", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("\"lines\":[]"),
        "successor replayed its predecessor: {out}"
    );
    assert!(!out.contains("first life"), "{out}");

    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "phoenix",
        "--summary",
        "second life",
    ]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "inbox", "phoenix", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(out.contains("second life"), "{out}");
    assert!(!out.contains("first life"), "{out}");
}

/// LC-08: kill clears the approval-deadline sidecar on both the plain and
/// the forget path (a stale sidecar would sweep a later same-name pending
/// incarnation by the dead one's deadline), and forget purges the status
/// channel so no report can merge into a successor.
#[test]
fn kill_clears_the_approval_deadline_and_forget_purges_the_status_channel() {
    let p = Project::new("kill-sidecars");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "pendingone",
        "--approve",
        "--approve-timeout",
        "60",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    fs::write(p.dir.join("sessions"), "").unwrap();
    let sidecar = tst02_sidecar(&p, "pendingone");
    assert!(
        sidecar.is_file(),
        "pending spawn must write its deadline sidecar"
    );
    let record = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .expect("pending spawn must write a record");
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = state_dir(&p.dir)
        .join("status")
        .join(format!("{stem}.status"));
    fs::create_dir_all(channel.parent().unwrap()).unwrap();
    fs::write(&channel, "done\n9999999999\n").unwrap();

    let (ok, _, err) = p.run(&["worker", "kill", "pendingone", "--forget"]);
    assert!(ok, "{err}");
    assert!(!sidecar.exists(), "deadline sidecar survived --forget");
    assert!(!channel.exists(), "status channel survived --forget");

    // SPEC-01 §4/D1 (supersedes the pre-matrix expectation pinned here
    // before): a plain kill is a `Kill` status write, and the frozen
    // matrix refuses `pending -> killed`. The refusal must be bounded -
    // sidecar, record and `pending` status all intact - and name the
    // legal exit. The documented route is deny then `kill --forget`
    // (deletion, not a status write), which removes record and sidecar.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "pendingtwo",
        "--approve",
        "--approve-timeout",
        "60",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "pendingtwo");
    assert!(sidecar.is_file());
    let (ok, _, err) = p.run(&["worker", "kill", "pendingtwo"]);
    assert!(!ok, "plain kill of a pending worker must be refused");
    assert!(err.contains("pending"), "{err}");
    assert!(err.contains("deny"), "{err}");
    assert!(err.contains("--forget"), "{err}");
    assert!(
        sidecar.is_file(),
        "a refused plain kill cleared the deadline"
    );
    assert_eq!(
        tst02_disk_status(&p, "pendingtwo"),
        "pending",
        "a refused plain kill rewrote the status"
    );
    let (ok, _, err) = p.run(&["worker", "deny", "pendingtwo", "no longer needed"]);
    assert!(ok, "{err}");
    assert!(!sidecar.exists(), "deny left the deadline sidecar behind");
    assert_eq!(tst02_disk_status(&p, "pendingtwo"), "denied");
    let (ok, _, err) = p.run(&["worker", "kill", "pendingtwo", "--forget"]);
    assert!(ok, "{err}");
    assert!(
        !sidecar.exists(),
        "deadline sidecar survived deny + --forget"
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"pendingtwo\""), "{json}");

    // The plain-kill half of LC-08 stands for a status the Kill column
    // allows: a `running` worker with a deadline sidecar beside it is
    // marked `killed` and the sidecar is cleared.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "runkill", "--task", "x"]);
    assert!(ok, "{err}");
    let sidecar = tst02_sidecar(&p, "runkill");
    fs::write(&sidecar, "9999999999\n").unwrap();
    let (ok, _, err) = p.run(&["worker", "kill", "runkill"]);
    assert!(ok, "{err}");
    assert!(!sidecar.exists(), "deadline sidecar survived a plain kill");
    assert_eq!(tst02_disk_status(&p, "runkill"), "killed");
}

/// SPEC-01 §4 (Kill, D1/D2) — a plain kill is a status write: `denied`
/// (the audit trace of a refused request) cannot be marked `killed`,
/// and the refusal leaves the record intact. Removal is not a status
/// write, so `kill --forget` still removes a `denied` record - and a
/// `pending` one directly, with no deny first. RED before the Kill
/// wiring (plain kill marked both `killed`); the forget arms are the
/// pre-existing deletion route, unchanged.
#[test]
fn spec01_kill_plain_refuses_denied_and_forget_still_removes_it() {
    let p = Project::new("spec01-kill-denied");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "deniedkill",
        "--approve",
        "--approve-timeout",
        "3600",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "deny", "deniedkill", "no"]);
    assert!(ok, "{err}");
    assert_eq!(tst02_disk_status(&p, "deniedkill"), "denied");

    let (ok, _, err) = p.run(&["worker", "kill", "deniedkill"]);
    assert!(!ok, "plain kill of a denied worker must be refused");
    assert!(err.contains("denied"), "{err}");
    assert!(err.contains("--forget"), "{err}");
    assert_eq!(
        tst02_disk_status(&p, "deniedkill"),
        "denied",
        "a refused plain kill rewrote the audit trace"
    );

    let (ok, _, err) = p.run(&["worker", "kill", "deniedkill", "--forget"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"deniedkill\""), "{json}");

    // Direct forget of a still-pending request: deletion, no deny needed.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "pendforget",
        "--approve",
        "--approve-timeout",
        "3600",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "kill", "pendforget", "--forget"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"pendforget\""), "{json}");
}

/// SPEC-01 §4 (Kill, D2) — the Kill column is the explicit closure of a
/// session that may still be open: `done|error|paused -> killed` passes
/// and keeps the record. An already-`killed` plain kill is the caller's
/// no-op (SPEC-01 §4): it succeeds and the status stays `killed`, with
/// no `killed -> killed` write behind it.
#[test]
fn spec01_kill_plain_marks_done_error_and_paused_killed_and_killed_is_noop() {
    let p = Project::new("spec01-kill-allowed");
    write_config(&p.dir);
    for (name, settled) in [
        ("killdone", "done"),
        ("killerror", "error"),
        ("killpaused", "paused"),
    ] {
        spawn_one(&p, name);
        let (ok, _, err) = p.run(&["worker", "status", name, settled]);
        assert!(ok, "{err}");
        let (ok, _, err) = p.run(&["worker", "kill", name]);
        assert!(ok, "{err}");
        assert_eq!(tst02_disk_status(&p, name), "killed", "{name}");
    }
    // Second plain kill of an already-killed worker: no-op success.
    let (ok, _, err) = p.run(&["worker", "kill", "killdone"]);
    assert!(ok, "{err}");
    assert_eq!(tst02_disk_status(&p, "killdone"), "killed");
}

/// SPEC-01 §4 (Kill) — the subtree is judged before anything closes: a
/// `running` parent with a `pending` child refuses the plain kill as a
/// whole (naming the child), the parent's session is not closed and no
/// status moves. `kill --forget` remains the deletion route and still
/// cascades over the whole subtree, pending child included. RED before
/// the Kill wiring (the plain kill closed and marked the whole subtree).
#[test]
fn spec01_kill_plain_refuses_subtree_with_pending_descendant_without_closing_it() {
    let p = Project::new("spec01-kill-subtree");
    write_config(&p.dir);
    spawn_one(&p, "treemain");
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "treechild",
            "--approve",
            "--approve-timeout",
            "3600",
            "--task",
            "x",
        ],
        &[("MX_AGENT", "treemain")],
    );
    assert!(ok, "{err}");
    assert_eq!(tst02_disk_status(&p, "treechild"), "pending");

    let (ok, _, err) = p.run(&["worker", "kill", "treemain"]);
    assert!(!ok, "plain kill over a pending descendant must be refused");
    assert!(err.contains("treechild"), "{err}");
    assert!(err.contains("pending"), "{err}");
    assert_eq!(tst02_disk_status(&p, "treemain"), "running");
    assert_eq!(tst02_disk_status(&p, "treechild"), "pending");
    let sessions = p.fake_sessions();
    assert!(
        sessions.contains("mx-treemain"),
        "a refused plain kill closed a session: {sessions}"
    );

    let (ok, _, err) = p.run(&["worker", "kill", "treemain", "--forget"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"treemain\""), "{json}");
    assert!(!json.contains("\"name\":\"treechild\""), "{json}");
}

/// The options scan used to reject `kill --weird` outright, so a worker
/// whose name starts with two dashes could never be closed.
#[test]
fn kill_accepts_a_worker_name_that_starts_with_dashes() {
    let p = Project::new("kill-dash");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "--weird", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "kill", "--weird"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"killed\""), "{json}");
    // The flag-first order must still work for such a name too.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "--weird2", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "kill", "--forget", "--weird2"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("--weird2"), "{json}");
}

#[test]
fn forget_removes_the_omp_session_directory() {
    let p = Project::new("omp-forget");
    write_omp_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alpha", "--task", "x"]);
    assert!(ok, "{err}");
    let dir = state_dir(&p.dir).join("omp/sessions/mx-alpha");
    assert!(dir.is_dir(), "OMP session directory was not created");
    let (ok, _, err) = p.run(&["worker", "kill", "alpha", "--forget"]);
    assert!(ok, "{err}");
    assert!(!dir.exists(), "OMP session directory survived --forget");
}

/// A crash between session creation and the record write leaves an untracked
/// session. `kill --forget NAME` should still close the derived session.
#[test]
fn forget_closes_an_untracked_session_with_no_record() {
    let p = Project::new("forget-untracked");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "orphan", "--task", "x"]);
    assert!(ok, "{err}");
    let workers = state_dir(&p.dir).join("workers");
    for entry in fs::read_dir(&workers).unwrap().flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
            fs::remove_file(entry.path()).unwrap();
        }
    }
    let (ok, _, err) = p.run(&["worker", "kill", "orphan", "--forget"]);
    assert!(ok, "{err}");
    let sessions = p.fake_sessions();
    assert!(!sessions.contains("mx-orphan"), "{sessions}");
}

/// A worker that runs `mx worker kill` on its own name used to close its own
/// tmux session: the harness died mid-turn, so it never reported and its
/// parent waited out the timeout with no result. The kill is now refused.
#[test]
fn kill_refuses_the_callers_own_session() {
    let p = Project::new("kill-self");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "solo", "--task", "x"]);
    assert!(ok, "{err}");
    let before = p.logged();
    let (ok, _, err) = p.run_env(&["worker", "kill", "solo"], &[("MX_WORKER", "solo")]);
    assert!(!ok, "a worker must not close its own session");
    assert!(err.contains("refusing to close `solo`"), "{err}");
    assert!(err.contains("--force"), "{err}");
    // Nothing was closed and the record is untouched.
    assert_eq!(p.logged(), before, "{}", p.logged());
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"solo\""), "{json}");
    assert!(!json.contains("\"status\":\"killed\""), "{json}");
}

/// The override is explicit and still works, for a caller that means it.
#[test]
fn kill_force_closes_the_callers_own_session() {
    let p = Project::new("kill-self-force");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "solo", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run_env(
        &["worker", "kill", "solo", "--force"],
        &[("MX_WORKER", "solo")],
    );
    assert!(ok, "{err}");
    assert!(out.contains("solo closed"), "{out}");
    assert!(p.logged().contains("kill-session"), "{}", p.logged());
}

/// Killing an ancestor takes its whole subtree with it, so the descendant is
/// inside the session being closed and is refused for the same reason.
#[test]
fn kill_refuses_an_ancestor_of_the_caller() {
    let p = Project::new("kill-ancestor");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "x"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let before = p.logged();
    let (ok, _, err) = p.run_env(&["worker", "kill", "lead"], &[("MX_WORKER", "child")]);
    assert!(!ok, "a worker must not close its ancestor's session");
    assert!(err.contains("refusing to close `lead`"), "{err}");
    assert!(err.contains("child"), "{err}");
    assert_eq!(p.logged(), before, "{}", p.logged());
}

/// A worker closes its own descendants freely and nobody else, whatever it
/// passes; the user closes anyone.
#[test]
fn a_worker_kills_its_descendants_and_nobody_else() {
    let p = Project::new("kill-rights");
    family(&p, "running");
    for (caller, target) in [
        ("lead", "other"),
        ("mid", "lead"),
        ("leaf", "mid"),
        ("ghost", "other"),
        ("ghost", "ghost"),
    ] {
        for flags in [&[][..], &["--force"], &["--forget", "--force"]] {
            if caller == target && !flags.contains(&"--forget") {
                continue; // no such worker: another error
            }
            let args = [&["worker", "kill", target], flags].concat();
            let (ok, _, err) = p.run_env(&args, &[("MX_WORKER", caller)]);
            assert!(!ok, "{caller} closed {target} with {flags:?}");
            assert!(
                err.contains(&format!("refusing to close `{target}`")),
                "{err}"
            );
            assert!(!err.contains('\\'), "{err}");
        }
    }
    for name in ["lead", "mid", "leaf", "other"] {
        assert!(has_record(&p, name), "{name}");
    }
    let lead = [("MX_WORKER", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "kill", "leaf", "--forget"], &lead);
    assert!(ok, "grandchild: {err}");
    let (ok, _, err) = p.run_env(&["worker", "kill", "mid", "--forget"], &lead);
    assert!(ok, "child: {err}");
    let (ok, _, err) = p.run(&["worker", "kill", "other", "--forget"]);
    assert!(ok, "user: {err}");
    assert!(!has_record(&p, "leaf") && !has_record(&p, "mid") && !has_record(&p, "other"));
}

/// `kill --forget` on a name whose record is already gone still keeps the
/// outbox (policy: `sandbox/` is the worker's workspace), so dropping the
/// cursor let a same-name successor replay the predecessor's result lines.
/// With no record the project root is the only directory mx can assume, and the
/// cursor is moved to the outbox's EOF there.
#[test]
fn a_record_less_forget_seeds_the_cursor_instead_of_dropping_it() {
    let p = Project::new("forget-seed");
    write_config(&p.dir);
    let outbox = p.dir.join("sandbox/ghost/OUTBOX.jsonl");
    fs::create_dir_all(outbox.parent().unwrap()).unwrap();
    let lines = "{\"summary\":\"old result\",\"ok\":true}\n";
    fs::write(&outbox, lines).unwrap();

    let (ok, _, err) = p.run(&["worker", "kill", "ghost", "--forget"]);
    assert!(ok, "{err}");

    let workers = state_dir(&p.dir).join("workers");
    let cursor = fs::read_dir(&workers)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.to_str()
                .is_some_and(|name| name.ends_with(".inbox.cursor"))
        })
        .unwrap_or_else(|| panic!("no cursor written under {}", workers.display()));
    // The persisted cursor is plain JSON (`{"byte_offset":N,...}`), so the
    // offset is read directly instead of pinning an encoder.
    let saved = fs::read_to_string(&cursor).unwrap();
    let offset = saved
        .split("\"byte_offset\":")
        .nth(1)
        .map_or_default(|rest| {
            rest.trim_start()
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        });
    assert_eq!(
        offset,
        lines.len().to_string(),
        "the cursor was not seeded at the outbox EOF ({}): {saved}",
        cursor.display()
    );
}
