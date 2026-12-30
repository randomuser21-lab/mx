//! A launch and a relaunch, seen from the other processes that read the record
//! meanwhile, and what is left when one of them fails, is overtaken by a
//! `kill --forget`, or dies half way (P0-04, P0-06, P0-09, P1-06, P1-07, P1-09,
//! TEST-16).

mod common;

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

const TASK: &str = "port the parser";

fn record_path(p: &Project) -> PathBuf {
    let mut records = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        // A message leaves its log beside the record.
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"));
    let path = records.next().expect("no record");
    assert!(records.next().is_none(), "one worker per test");
    path
}

fn record(p: &Project) -> String {
    fs::read_to_string(record_path(p)).unwrap()
}

/// One string or number field of the record, empty when absent.
fn field(p: &Project, key: &str) -> String {
    let text = record(p);
    text.lines()
        .find_map(|line| line.trim().strip_prefix(&format!("\"{key}\": ")))
        .map_or_default(|value| value.trim_end_matches(',').trim_matches('"').to_string())
}

/// Mark the record as being launched since `at`, with no session yet.
fn mark_starting(p: &Project, at: u64) {
    let text = record(p).replacen('{', &format!("{{\n  \"starting\": {at},"), 1);
    fs::write(record_path(p), text).unwrap();
    p.set_fake_sessions("");
}

/// Age that mark, as if the launcher had died a while ago.
fn expire_launch(p: &Project) {
    let mark = format!("\"starting\": {}", field(p, "starting"));
    let text = record(p).replace(&mark, "\"starting\": 1");
    fs::write(record_path(p), text).unwrap();
}

fn spawned(tag: &str) -> Project {
    let p = Project::new(tag);
    write_config(&p.dir);
    ok(&p, &["worker", "spawn", "--name", "w", "--task", TASK]);
    p
}

fn ok(p: &Project, args: &[&str]) -> (String, String) {
    let (ok, out, err) = p.run(args);
    assert!(ok, "{args:?}: {out}{err}");
    (out, err)
}

fn refused(p: &Project, args: &[&str]) -> String {
    let (ok, out, err) = p.run(args);
    assert!(!ok, "{args:?} must fail: {out}{err}");
    err
}

fn finished_events(p: &Project) -> usize {
    fs::read_to_string(state_dir(&p.dir).join("events.jsonl"))
        .unwrap_or_default()
        .matches("worker.finished")
        .count()
}

/// Run `script` when tmux is asked for `verb`, before it answers: another
/// process acting in the middle of a launch.
fn on_tmux(p: &Project, verb: &str, script: &str) {
    let fake = p.dir.join("tmux");
    let real = p.dir.join("tmux-fake");
    if !real.exists() {
        fs::rename(&fake, &real).unwrap();
    }
    fs::write(
        &fake,
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" {verb} \"*) {script} ;; esac\nexec {} \"$@\"\n",
            shell_quote(&real.display().to_string())
        ),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
}

/// P0-06: until the session exists, its absence is not an exit, and nobody else
/// may launch or write to the worker.
#[test]
fn a_worker_being_launched_is_left_alone() {
    let p = spawned("relaunch-starting");
    assert_eq!(
        field(&p, "starting"),
        "",
        "a finished launch keeps its mark"
    );
    mark_starting(&p, epoch_secs());
    let (list, _) = ok(&p, &["worker", "list", "--json"]);
    assert!(list.contains("\"status\":\"running\""), "{list}");
    assert!(
        !list.contains("\"starting\""),
        "an internal field leaked: {list}"
    );
    assert_eq!(finished_events(&p), 0);
    let launches = p.logged().matches("new-session").count();
    ok(&p, &["restore"]);
    for args in [
        &["worker", "send", "w", "hello"][..],
        &["worker", "restart", "w"],
    ] {
        let err = refused(&p, args);
        assert!(err.contains("still starting"), "{args:?}: {err}");
    }
    let (_, out, _) = p.run(&["worker", "wait", "w", "--timeout", "1"]);
    assert!(out.contains("pending: w"), "{out}");
    assert_eq!(p.logged().matches("new-session").count(), launches);

    // The launcher died: the mark expires and the worker can be restored.
    expire_launch(&p);
    let (list, _) = ok(&p, &["worker", "list", "--json"]);
    assert!(list.contains("\"status\":\"exited\""), "{list}");
    assert_eq!(finished_events(&p), 1);
    let (out, _) = ok(&p, &["restore"]);
    assert!(out.contains("restored  w"), "{out}");
    assert_eq!(field(&p, "starting"), "");
    // It runs again, so its next end is news again.
    p.set_fake_sessions("");
    ok(&p, &["worker", "list"]);
    assert_eq!(finished_events(&p), 2);
}

/// TEST-16: mx killed in the middle of a relaunch. The record is there at every
/// step, with its task, and a later restore works from it.
#[test]
fn a_relaunch_that_dies_half_way_can_be_restored() {
    for (verb, command) in [
        ("kill-session", &["worker", "restart", "w"][..]),
        ("new-session", &["worker", "restart", "w"]),
        ("respawn-pane", &["worker", "restart", "w"]),
        ("new-session", &["restore"]),
    ] {
        let p = spawned("relaunch-crash");
        let conversation = field(&p, "conversation");
        if command[0] == "restore" {
            p.set_fake_sessions("");
        }
        on_tmux(&p, verb, "kill -9 $PPID; exit 1");
        refused(&p, command);
        assert_eq!(field(&p, "task"), TASK, "{command:?} at {verb}");
        assert_ne!(field(&p, "starting"), "", "{command:?} at {verb}");

        on_tmux(&p, "none", ":");
        p.set_fake_sessions("");
        expire_launch(&p);
        let (out, _) = ok(&p, &["restore"]);
        assert!(out.contains("restored  w"), "{command:?} at {verb}: {out}");
        assert_eq!(field(&p, "task"), TASK);
        assert_ne!(conversation, "");
    }
}

/// TEST-16, P0-09: an approval that dies half way keeps the request's task and
/// deadline.
#[test]
fn an_approval_that_dies_half_way_keeps_the_worker() {
    let p = Project::new("relaunch-crash-approve");
    write_config(&p.dir);
    let spawn = ["worker", "spawn", "--name", "w", "--task", TASK];
    ok(
        &p,
        &[&spawn[..], &["--approve", "--approve-timeout", "3600"]].concat(),
    );
    on_tmux(&p, "new-session", "kill -9 $PPID; exit 1");
    refused(&p, &["worker", "approve", "w"]);
    assert_eq!(field(&p, "task"), TASK);
    let deadline = state_dir(&p.dir).join("approvals/w");
    assert!(
        deadline.exists(),
        "the deadline went before the launch succeeded"
    );
}

/// P0-09: a restore that fails leaves the record as it was.
#[test]
fn a_failed_restore_keeps_the_record() {
    let p = spawned("relaunch-restore-fail");
    p.set_fake_sessions("");
    let before = record(&p);
    let (ok, out, _) = p.run_env(&["restore"], &[("MX_FAKE_NEW_SESSION_FAIL", "1")]);
    assert!(!ok && out.contains("new-session failed"), "{out}");
    assert_eq!(record(&p), before);
}

/// P0-09: a `kill`, with or without `--forget`, that lands during a relaunch
/// wins, whether the launch fails or not.
#[test]
fn a_kill_during_a_relaunch_wins() {
    let forget = "rm -f";
    let mark = "sed -i 's/\"status\": \"running\"/\"status\": \"killed\"/'";
    for (kill, fail, wanted) in [
        (forget, "0", "removed while"),
        (forget, "1", "removed while launching"),
        (mark, "0", "settled (killed) while"),
        (mark, "1", "closed while launching"),
    ] {
        let p = spawned("relaunch-kill");
        let path = record_path(&p);
        on_tmux(&p, "respawn-pane", &format!("{kill} '{}'", path.display()));
        let (ok, out, err) = p.run_env(
            &["worker", "restart", "w"],
            &[("MX_FAKE_RESPAWN_PANE_FAIL", fail)],
        );
        assert!(!ok && err.contains(wanted), "{out}{err}");
        assert!(!p.fake_sessions().contains("mx-w"), "its session stayed");
        if kill == forget {
            assert!(!path.exists(), "the forgotten worker came back");
        } else {
            assert_eq!(field(&p, "status"), "killed");
        }
    }
}

/// A worker may report its result before `mx` is done launching it. That is a
/// success: its session stays and so does its status.
#[test]
fn a_result_during_a_launch_is_not_a_failure() {
    let p = spawned("relaunch-quick");
    let path = record_path(&p);
    let done = "sed -i 's/\"status\": \"running\"/\"status\": \"done\"/'";
    on_tmux(&p, "respawn-pane", &format!("{done} '{}'", path.display()));
    ok(&p, &["worker", "restart", "w"]);
    assert!(p.fake_sessions().contains("mx-w"), "its session was closed");
    assert_eq!(field(&p, "status"), "done");
    assert!(!record(&p).contains("\"starting\""));
}

/// P2-19: a worker that cannot be restored does not hide the others.
#[test]
fn restore_reports_every_worker() {
    let p = spawned("relaunch-restore-all");
    ok(&p, &["worker", "spawn", "--name", "x", "--task", TASK]);
    p.set_fake_sessions("");
    let lock = state_dir(&p.dir).join("workers.lock");
    let broken = format!("rm -rf '{0}'; mkdir '{0}'", lock.display());
    on_tmux(&p, "has-session", &broken);
    let (ok, out, _) = p.run(&["restore"]);
    assert!(!ok, "{out}");
    assert!(out.contains("failed    w:"), "{out}");
    assert!(out.contains("failed    x:"), "{out}");
}

/// P1-06: a session that a failed launch could not close keeps its record.
#[test]
fn a_session_that_cannot_be_closed_keeps_its_record() {
    let p = Project::new("relaunch-left");
    write_config(&p.dir);
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "w", "--task", TASK],
        &[
            ("MX_FAKE_RESPAWN_PANE_FAIL", "1"),
            ("MX_FAKE_KILL_SESSION_FAIL", "1"),
        ],
    );
    assert!(!ok && err.contains("mx worker kill w --forget"), "{err}");
    assert!(p.fake_sessions().contains("mx-w"));
    assert_eq!(field(&p, "session"), "mx-w");
}

fn last_launch(p: &Project) -> String {
    respawn_commands(&p.logged()).pop().unwrap()
}

/// P0-04: Claude Code continues the conversation mx named, unless there is none
/// or `--fresh` asks for a new one.
#[test]
fn claude_continues_its_own_conversation() {
    let p = Project::new("relaunch-claude");
    p.fake_bin("claude");
    ok(&p, &["worker", "spawn", "--name", "w", "--task", TASK]);
    let id = field(&p, "conversation");
    let bytes = id.as_bytes();
    assert_eq!((id.len(), bytes[14]), (36, b'4'), "{id}");
    assert!(b"89ab".contains(&bytes[19]), "{id}");
    let first = last_launch(&p);
    assert!(first.contains(&format!("--session-id {id}")), "{first}");
    assert!(first.contains(TASK), "{first}");

    let project = p.dir.canonicalize().unwrap().display().to_string();
    let folder = project.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let saved = p.dir.join("test-home/.claude/projects").join(folder);
    fs::create_dir_all(&saved).unwrap();
    fs::write(saved.join(format!("{id}.jsonl")), "{}\n").unwrap();
    for command in [&["worker", "restart", "w"][..], &["restore"]] {
        p.set_fake_sessions("");
        ok(&p, command);
        let resumed = last_launch(&p);
        assert!(resumed.contains(&format!("--resume {id}")), "{resumed}");
        assert!(resumed.contains("mx restarted your session"), "{resumed}");
        assert!(!resumed.contains(TASK), "{resumed}");
        assert_eq!(field(&p, "task"), TASK);
        assert_eq!(field(&p, "status"), "running");
        assert_eq!(field(&p, "conversation"), id);
    }

    ok(&p, &["worker", "restart", "w", "--fresh"]);
    let fresh_id = field(&p, "conversation");
    assert_ne!(fresh_id, id);
    let fresh = last_launch(&p);
    assert!(
        fresh.contains(&format!("--session-id {fresh_id}")),
        "{fresh}"
    );
    assert!(fresh.contains(TASK), "{fresh}");

    // Nothing was saved for this one.
    let (_, err) = ok(&p, &["worker", "restart", "w"]);
    assert!(err.contains("starts over"), "{err}");
    let again = last_launch(&p);
    assert!(again.contains("--session-id"), "{again}");
    assert!(!again.contains(&fresh_id), "{again}");
    assert!(again.contains(TASK), "{again}");
}

/// P1-07: a restart stays in the session of this worker, and a successor of the
/// same name does not get it.
#[test]
fn opencode_keeps_one_session_per_worker() {
    let p = Project::new("relaunch-opencode");
    p.fake_bin("opencode");
    let spawn = ["worker", "spawn", "--name", "w", "--harness", "opencode"];
    let session = |p: &Project| {
        let launch = p.logged();
        let at = launch.rfind("--session ses_").expect("no session id") + 10;
        let id: String = launch[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || "_-".contains(*c))
            .collect();
        id
    };
    ok(&p, &[&spawn[..], &["--task", TASK]].concat());
    let first = session(&p);
    assert!(first.ends_with(&field(&p, "conversation")), "{first}");
    ok(&p, &["worker", "restart", "w"]);
    assert_eq!(session(&p), first);
    ok(&p, &["worker", "kill", "w", "--forget"]);
    ok(&p, &[&spawn[..], &["--task", TASK]].concat());
    assert_ne!(session(&p), first);
}

/// P1-07: Pi continues in the folder mx gave to this conversation, once it has
/// saved something there.
#[test]
fn pi_continues_in_the_folder_of_its_conversation() {
    let p = Project::new("relaunch-pi");
    p.fake_bin("pi");
    let spawn = ["worker", "spawn", "--name", "w", "--harness", "pi"];
    ok(&p, &[&spawn[..], &["--task", TASK]].concat());
    let folder = |p: &Project| {
        state_dir(&p.dir)
            .join("pi/sessions/mx-w")
            .join(field(p, "conversation"))
    };
    let first = folder(&p);
    let flag = format!("--session-dir {}", first.display());
    let launch = last_launch(&p);
    assert!(launch.contains(&flag), "{launch}");
    assert!(!launch.contains("--continue"), "{launch}");

    fs::write(first.join("2026-01-01_x.jsonl"), "{}\n").unwrap();
    ok(&p, &["worker", "restart", "w"]);
    let resumed = last_launch(&p);
    assert!(resumed.contains(&format!("{flag} --continue")), "{resumed}");
    assert!(resumed.contains("mx restarted your session"), "{resumed}");
    assert!(!resumed.contains(TASK), "{resumed}");

    // The new conversation has nothing saved, and the old one is not taken up.
    ok(&p, &["worker", "restart", "w", "--fresh"]);
    let (_, err) = ok(&p, &["worker", "restart", "w"]);
    assert!(err.contains("starts over"), "{err}");
    let again = last_launch(&p);
    assert!(again.contains(TASK), "{again}");
    assert!(!again.contains("--continue"), "{again}");
    assert_ne!(folder(&p), first);

    ok(&p, &["worker", "kill", "w", "--forget"]);
    assert!(!first.exists());
}

/// P1-09: `freebuff --continue` takes the newest conversation of the folder.
#[test]
fn freebuff_starts_over_when_a_sibling_shares_its_folder() {
    let p = Project::new("relaunch-freebuff");
    p.fake_bin("freebuff");
    let config = state_dir(&p.dir).join("config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[general]\nbrief = false\n").unwrap();
    for name in ["w", "sibling"] {
        let spawn = ["worker", "spawn", "--name", name, "--harness", "freebuff"];
        ok(&p, &[&spawn[..], &["--task", TASK]].concat());
    }
    let typed = sent_texts(&p).matches(TASK).count();
    let (_, err) = ok(&p, &["worker", "restart", "w"]);
    assert!(err.contains("worker `sibling` uses the same one"), "{err}");
    assert!(!last_launch(&p).contains("--continue"));
    assert_eq!(sent_texts(&p).matches(TASK).count(), typed + 1);

    ok(&p, &["worker", "kill", "sibling", "--forget"]);
    ok(&p, &["worker", "restart", "w"]);
    assert!(last_launch(&p).contains("--continue"));
    assert_eq!(sent_texts(&p).matches(TASK).count(), typed + 1);
}

/// A relaunch that could not type the task is not a success, and the next one
/// types it, unless a message gave the worker something else to do.
#[test]
fn a_task_that_was_not_typed_is_typed_by_the_next_relaunch() {
    let p = Project::new("relaunch-untyped");
    p.fake_bin("freebuff");
    let spawn = ["worker", "spawn", "--name", "w", "--harness", "freebuff"];
    ok(&p, &[&spawn[..], &["--task", TASK]].concat());
    let broken = [
        ("MX_FAKE_SEND_KEYS_FAIL", "1"),
        ("MX_FAKE_PASTE_BUFFER_FAIL", "1"),
    ];
    let (worked, out, err) = p.run_env(&["worker", "restart", "w", "--fresh"], &broken);
    assert!(!worked && err.contains("without its task"), "{out}{err}");
    assert_eq!(field(&p, "task"), TASK);
    assert!(p.fake_sessions().contains("mx-w"));
    assert_eq!(field(&p, "undelivered"), "true");

    let typed = sent_texts(&p).matches(TASK).count();
    let (_, err) = ok(&p, &["worker", "restart", "w"]);
    assert!(err.contains("before the task was typed"), "{err}");
    assert!(!last_launch(&p).contains("--continue"));
    assert_eq!(sent_texts(&p).matches(TASK).count(), typed + 1);
    assert_eq!(field(&p, "undelivered"), "");

    let (failed, ..) = p.run_env(&["worker", "restart", "w", "--fresh"], &broken);
    assert!(!failed);
    ok(&p, &["worker", "send", "w", "do this instead"]);
    assert_eq!(field(&p, "undelivered"), "");
    let typed = sent_texts(&p).matches(TASK).count();
    ok(&p, &["worker", "restart", "w"]);
    assert!(last_launch(&p).contains("--continue"));
    assert_eq!(sent_texts(&p).matches(TASK).count(), typed);
}

/// A launcher that died once the harness was up leaves its mark. The task was
/// delivered all the same, so a later restart must not start it over.
#[test]
fn a_mark_left_by_a_launch_that_worked_does_not_redo_the_task() {
    for refreshed in [true, false] {
        let p = Project::new("relaunch-mark");
        p.fake_bin("omp");
        let spawn = ["worker", "spawn", "--name", "w", "--harness", "omp"];
        ok(&p, &[&spawn[..], &["--task", TASK]].concat());
        let sessions = p.fake_sessions();
        mark_starting(&p, 1);
        p.set_fake_sessions(&sessions);
        if refreshed {
            ok(&p, &["worker", "list"]);
            assert_eq!(field(&p, "starting"), "");
        }
        ok(&p, &["worker", "restart", "w"]);
        let resumed = last_launch(&p);
        assert!(resumed.contains("--continue"), "{resumed}");
        assert!(!resumed.contains(TASK), "{resumed}");
    }
}

/// A harness may answer a message while `send` still checks that it arrived.
/// The worker is running by then, so its second result counts.
#[test]
fn a_result_during_a_send_counts() {
    let p = spawned("relaunch-quick-answer");
    let submit = ["worker", "submit-result", "w", "--summary", "one", "--fail"];
    let _ = p.run(&submit);
    assert_eq!(field(&p, "status"), "error");
    let answer = format!(
        "{} worker submit-result w --ok --summary two >/dev/null",
        shell_quote(&mx().display().to_string())
    );
    on_tmux(&p, "send-keys", &answer);
    ok(&p, &["worker", "send", "w", "try again"]);
    assert_eq!(field(&p, "status"), "done");
    assert_eq!(finished_events(&p), 2);
}
