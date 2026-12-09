#![warn(unfulfilled_lint_expectations)]

// Long scenario functions are the shape of these suites: one test, one
// documented story. The length is the documentation, not a smell.
#![expect(clippy::too_many_lines)]
mod common;

use common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
#[test]
fn spawn_never_records_a_worker_as_orchestrator() {
    let p = Project::new("orchestrator");
    write_config(&p.dir);
    // The user's own session, which mx does not manage.
    fs::write(p.dir.join("sessions"), "work\n").unwrap();
    let tmux_env = [("TMUX", "/tmp/tmux-1000/default,1,0")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "lead", "--task", "x"],
        &tmux_env,
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "second", "--task", "y"],
        &tmux_env,
    );
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"orchestrator\":\"work\""), "{json}");
    assert!(!json.contains("\"orchestrator\":\"mx-lead\""), "{json}");
    assert!(!json.contains("\"orchestrator\":\"mx-second\""), "{json}");
}

/// `mx worker send` reports success once tmux accepted the bytes, but a
/// harness TUI reads the text and the Enter in the same batch and drops the
/// Enter: the message parks in the composer while mx exits 0. Measured on
/// codex 0.169: one send in six lost back-to-back, five of thirteen in one
/// session. The regression guard is the gap between the text and the Enter.
#[test]
fn send_keeps_text_and_enter_in_separate_reads() {
    let p = Project::new("send-gap");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let stamps = |dir: &Path| -> Vec<String> {
        fs::read_to_string(dir.join("stamps.log"))
            .unwrap()
            .lines()
            .map(std::string::ToString::to_string)
            .collect()
    };
    let gap_ms = |a: &str, b: &str| -> u128 {
        let at = |line: &str| {
            line.split_whitespace()
                .next()
                .unwrap()
                .parse::<u128>()
                .unwrap()
        };
        (at(b) - at(a)) / 1_000_000
    };

    let (ok, _, err) = p.run(&["worker", "send", "lead", "ping"]);
    assert!(ok, "{err}");
    let log = p.logged();
    assert!(log.contains("send-keys -t =mx-lead: -l -- ping"), "{log}");
    let lines = stamps(&p.dir);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("ping"), "{lines:?}");
    assert!(lines[1].ends_with("Enter"), "{lines:?}");
    let gap = gap_ms(&lines[0], &lines[1]);
    assert!(
        gap >= 50,
        "text and Enter hit the pane {gap} ms apart: {lines:?}"
    );

    // The multiline path pastes a bracketed block; the submitting Enter must
    // stay a separate read there too, or the block parks unsent.
    let (ok, _, err) = p.run(&["worker", "send", "lead", "one\ntwo"]);
    assert!(ok, "{err}");
    let log = p.logged();
    assert!(log.contains("paste-buffer -d -p -b"), "{log}");
    let lines = stamps(&p.dir);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(lines[2].contains("paste-buffer"), "{lines:?}");
    assert!(lines[3].ends_with("Enter"), "{lines:?}");
    let gap = gap_ms(&lines[2], &lines[3]);
    assert!(
        gap >= 50,
        "paste and Enter hit the pane {gap} ms apart: {lines:?}"
    );
}

/// A send is not delivered because tmux accepted the keys: a harness that
/// repaints can leave the text on its input line while mx reports success.
/// The message path re-presses Enter once and logs the recovery, so a parked
/// message is never silently counted as delivered.
#[test]
fn a_parked_message_gets_one_more_enter() {
    let p = Project::new("send-parked");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let keystrokes = |dir: &Path| {
        fs::read_to_string(dir.join("stamps.log"))
            .unwrap_or_default()
            .lines()
            .count()
    };

    // The pane still shows the payload: the harness swallowed the Enter.
    let before = keystrokes(&p.dir);
    let (ok, _, err) = p.run_env(
        &["worker", "send", "lead", "ping"],
        &[("MX_FAKE_PANE", "ping")],
    );
    assert!(ok, "{err}");
    assert_eq!(
        keystrokes(&p.dir) - before,
        3,
        "text, first Enter, recovery Enter"
    );
    let trail = fs::read_to_string(p.dir.join(".mx/mx.log")).unwrap_or_default();
    assert!(trail.contains("still parked"), "{trail}");

    // An empty composer ignores the recovery Enter, so the ordinary path stays
    // at two keystrokes and no warning.
    let before = keystrokes(&p.dir);
    let (ok, _, err) = p.run(&["worker", "send", "lead", "pong"]);
    assert!(ok, "{err}");
    assert_eq!(keystrokes(&p.dir) - before, 2);
}

#[test]
fn spawn_is_idempotent_and_validates_names() {
    let p = Project::new("validation");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "same", "--task", "one"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["spawn", "--name", "same", "--task", "two"]);
    assert!(!ok);
    assert!(err.contains("already exists"));
    let (ok, _, err) = p.run(&["spawn", "--name", "x", "--harness", "nope"]);
    assert!(!ok);
    assert!(err.contains("unknown harness"));
    let (ok, _, err) = p.run(&["status", "same", "bogus"]);
    assert!(!ok);
    assert!(err.contains("invalid status"));
}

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
        let on_disk =
            fs::read_to_string(p.dir.join(".mx/workers").join(format!("{name}.json")))
                .unwrap();
        assert!(
            on_disk.contains(&format!("\"status\":\"{status}\"")),
            "{name} record moved: {on_disk}"
        );
    }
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

#[test]
fn list_json_exposes_the_parent_tree_shape() {
    let p = Project::new("json-parent");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let out = Command::new(mx())
        .args(["worker", "spawn", "--name", "child", "--task", "y"])
        .current_dir(&p.dir)
        .env_remove("MX_TOOLS")
        .env_remove("MX_PARENT")
        .env_remove("MX_TMUX_SOCKET")
        .env(
            "PATH",
            format!("{}:{}", p.dir.display(), std::env::var("PATH").unwrap()),
        )
        .env("MX_AGENT", "lead")
        .env("MX_PROJECT", &p.dir)
        .env("MX_STATE_MODE", "local")
        .env("MX_STATE_HOME", p.dir.join("state-home"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let parsed = Command::new("python3")
        .args(["-c", "import json,sys; json.load(sys.stdin)"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.as_mut().unwrap().write_all(json.as_bytes())?;
            child.wait()
        })
        .unwrap();
    assert!(parsed.success(), "invalid JSON: {json}");
    assert!(json.contains("\"parent\":\"lead\""), "{json}");
    assert!(json.contains("\"depth\":1"), "{json}");
    assert!(json.contains("\"socket\":"), "{json}");
}

#[test]
fn status_done_can_infer_agent_from_environment() {
    let p = Project::new("env");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "envagent", "--task", "x"]);
    assert!(ok, "{err}");
    let out = Command::new(mx())
        .args(["status", "done"])
        .current_dir(&p.dir)
        .env_remove("MX_TOOLS")
        .env_remove("MX_PARENT")
        .env_remove("MX_TMUX_SOCKET")
        .env("MX_AGENT", "envagent")
        .env("MX_PROJECT", &p.dir)
        .env("MX_STATE_MODE", "local")
        .env("MX_STATE_HOME", p.dir.join("state-home"))
        .env(
            "PATH",
            format!("{}:{}", p.dir.display(), std::env::var("PATH").unwrap()),
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (_, out, _) = p.run(&["list", "--json"]);
    assert!(out.contains("\"status\":\"done\""));
}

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
    assert!(!p.dir.join(".mx/workers").read_dir().unwrap().any(|e| {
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
    let parent_env = [("MX_AGENT", "lead")];
    for name in ["child", "grand"] {
        let mut cmd = Command::new(mx());
        cmd.args(["worker", "spawn", "--name", name, "--task", "x"])
            .current_dir(&p.dir)
            .env_remove("MX_TOOLS")
            .env_remove("MX_TMUX_SOCKET")
            .env(
                "PATH",
                format!("{}:{}", p.dir.display(), std::env::var("PATH").unwrap()),
            )
            .env("MX_PROJECT", &p.dir)
            .env("MX_STATE_MODE", "local")
            .env("MX_STATE_HOME", p.dir.join("state-home"))
            .env("MX_AGENT", if name == "child" { "lead" } else { "child" });
        let _ = &parent_env;
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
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
    fs::write(p.dir.join("sessions"), "").unwrap();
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
    fs::write(p.dir.join("sessions"), "mx-alive\n").unwrap();
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}");
    assert!(out.contains("dead"), "{out}");
    assert!(!out.contains("alive"), "{out}");
    assert!(!out.contains("finished"), "{out}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(sessions.contains("mx-dead"));
    assert!(!sessions.contains("mx-finished"));
    let log = p.logged();
    assert_eq!(log.matches("new-session -d -s mx-alive").count(), 1);
}

#[test]
fn forget_removes_a_record_whose_filename_was_renamed() {
    let p = Project::new("renamed");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "legacy", "--task", "x"]);
    assert!(ok, "{err}");
    let dir = p.dir.join(".mx/workers");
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
fn long_names_do_not_collide_on_session_names() {
    let p = Project::new("collision");
    write_config(&p.dir);
    let a = "reviewer-with-a-very-long-shared-prefix-alpha";
    let b = "reviewer-with-a-very-long-shared-prefix-bravo";
    let (ok, out_a, err) = p.run(&["spawn", "--name", a, "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, out_b, err) = p.run(&["spawn", "--name", b, "--task", "y"]);
    assert!(ok, "{err}");
    assert_ne!(
        out_a.split_whitespace().next(),
        out_b.split_whitespace().next()
    );
    let (_, json, _) = p.run(&["list", "--json"]);
    assert_eq!(json.matches("\"name\":").count(), 2);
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
    std::fs::write(p.dir.join("sessions"), "").unwrap();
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
        !p.dir.join(".mx/workers").read_dir().unwrap().any(|e| e
            .ok()
            .and_then(|e| e.file_name().to_str().map(|s| s.starts_with("ghost")))
            .unwrap_or(false)),
        "the record file survived"
    );
}

/// `mx worker prune` bulk-removes finished workers. The 17-done-session wave
/// was a `kill --forget` loop, one process per worker; prune does the same
/// kill+forget in one pass, scoped to done by default and to error with
/// --failed, and --dry-run removes nothing.
#[test]
fn prune_bulk_removes_done_and_failed_and_dry_run_removes_nothing() {
    let p = Project::new("prune");
    write_config(&p.dir);
    // Three done, two error, one still running.
    let records = [
        ("d1", "done"),
        ("d2", "done"),
        ("d3", "done"),
        ("e1", "error"),
        ("e2", "error"),
        ("r1", "running"),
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

    // --dry-run previews the done set and removes nothing.
    let (ok, out, err) = p.run(&["worker", "prune", "--dry-run"]);
    assert!(ok, "{err}");
    for name in ["d1", "d2", "d3"] {
        assert!(out.contains(name), "dry-run missed {name}: {out}");
    }
    assert!(!out.contains("e1"), "dry-run listed an error worker: {out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for (name, _) in records {
        assert!(
            json.contains(&format!("\"name\":\"{name}\"")),
            "dry-run removed {name}: {json}"
        );
    }

    // Default prune removes the done workers and keeps error + running.
    let (ok, _, err) = p.run(&["worker", "prune"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["d1", "d2", "d3"] {
        assert!(
            !json.contains(&format!("\"name\":\"{name}\"")),
            "prune kept {name}: {json}"
        );
    }
    for name in ["e1", "e2", "r1"] {
        assert!(
            json.contains(&format!("\"name\":\"{name}\"")),
            "prune removed {name}: {json}"
        );
    }
    // The record file is gone too, not just the listing.
    assert!(!p.dir.join(".mx/workers/d1.json").exists());

    // --failed clears the error workers and leaves the running one.
    let (ok, _, err) = p.run(&["worker", "prune", "--failed"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"e1\""), "{json}");
    assert!(!json.contains("\"name\":\"e2\""), "{json}");
    assert!(
        json.contains("\"name\":\"r1\""),
        "prune --failed took the running worker: {json}"
    );
}

/// The legacy spellings used to dispatch straight to `cmd_list/cmd_kill`, so a
/// restricted worker could read and kill through them.
/// `--root=/dir` was treated as an unknown command.
#[test]
fn root_equals_form_is_accepted() {
    let p = Project::new("root-eq");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[&format!("--root={}", p.dir.display()), "worker", "list"]);
    assert!(ok, "{err}");
}

/// Non-Latin names slugify to nothing, so without a hash suffix the second
/// spawn collided on the tmux session of the first.
#[test]
fn non_latin_names_do_not_share_a_session() {
    let p = Project::new("unicode-slug");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "日本語", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "中文", "--task", "x"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert_eq!(json.matches("mx-worker-").count(), 2, "{json}");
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

/// `--root=/path` inside a --task used to be stripped from the tail and
/// silently moved the project the worker was created in.
#[test]
fn task_text_containing_the_root_flag_stays_payload() {
    let p = Project::new("task-root");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "t1",
        "--task",
        "--root=/tmp/other",
    ]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"--root=/tmp/other\""), "{json}");
    // And the record stayed in this project rather than /tmp/other.
    assert!(json.contains(p.dir.to_str().unwrap()), "{json}");
}

/// `mx spawn --task --socket --approve` used to strip `--socket --approve` from
/// the tail (spawn was a "safe" command), eating the task value and failing with
/// "--task needs a value". A space-separated global-looking flag inside the tail
/// is payload, not a global option.
#[test]
fn spawn_task_value_that_looks_like_a_global_flag_stays_payload() {
    let p = Project::new("task-socket");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "t1", "--task", "--socket", "--approve"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"--socket\""), "{json}");
    // The record stayed in this project, not moved to a `--socket` target.
    assert!(json.contains(p.dir.to_str().unwrap()), "{json}");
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
        let state = std::fs::read_to_string(dir.join("sessions")).unwrap_or_default();
        std::fs::write(dir.join("sessions"), format!("{state}mx-late\n")).unwrap();
        let mut record = dir.join(".mx/workers/late-0000000000000000.json");
        if let Ok(entries) = dir.join(".mx/workers").read_dir() {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with("late") {
                    record = entry.path();
                }
            }
        }
        std::fs::write(
            &record,
            r#"{"name":"late","harness":"claude","task":"x","dir":"/tmp","session":"mx-late","created":1,"updated":1,"status":"waiting","orchestrator":"","parent":"","depth":0,"socket":"","mx_tools":null}"#,
        )
        .unwrap();
    });
    let (ok, out, err) = p.run(&["worker", "wait", "late", "--timeout", "20"]);
    handle.join().unwrap();
    assert!(ok, "{err}");
    assert!(!err.contains("unknown worker"), "{err}");
    assert!(out.contains("late"), "{out}");
}

/// `mx help prompt` printed the generic overview while `mx prompt --help`
/// silently ran the command. Both must answer with the page now.
#[test]
fn orchestrator_prompt_has_a_help_page() {
    let p = Project::new("prompt-help");
    let (ok, out, err) = p.run(&["help", "prompt"]);
    assert!(ok, "{err}");
    assert!(out.contains("orchestrator-prompt"), "{out}");
    let (ok, out, err) = p.run(&["orchestrator-prompt", "--help"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("Usage:") && out.contains("orchestrator-prompt"),
        "{out}"
    );
}
/// The playbook is compiled into mx, so a harness that has no skill tool still
/// reaches the same text with a plain shell command.
#[test]
fn orchestrator_skill_is_printable_from_any_harness() {
    let p = Project::new("skill-help");
    let (ok, out, err) = p.run(&["help", "orchestrator-skill"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx orchestrator-skill"), "{out}");

    let (ok, out, err) = p.run(&["orchestrator-skill", "--help"]);
    assert!(ok, "{err}");
    assert!(out.contains("--checklist"), "{out}");

    let (ok, out, err) = p.run(&["orchestrator-skill"]);
    assert!(ok, "{err}");
    assert!(out.contains("# Orchestrator supervision"), "{out}");
    assert!(
        !out.starts_with("---"),
        "frontmatter leaked into stdout: {out}"
    );
    assert!(out.contains("mx orchestrator-skill"), "{out}");

    let (ok, out, err) = p.run(&["supervision"]);
    assert!(ok, "{err}");
    assert_eq!(out, p.run(&["orchestrator-skill"]).1);

    let (ok, out, err) = p.run(&["orchestrator-skill", "--checklist"]);
    assert!(ok, "{err}");
    assert!(out.contains("Anti-patterns"), "{out}");

    let (ok, _, err) = p.run(&["orchestrator-skill", "--bogus"]);
    assert!(!ok, "an unknown flag must not print the playbook silently");
    assert!(err.contains("unknown option"), "{err}");
}

#[test]
fn worker_children_returns_only_direct_children() {
    let p = Project::new("children");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &lead,
    );
    assert!(ok, "{err}");
    let child = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "grand", "--task", "z"],
        &child,
    );
    assert!(ok, "{err}");
    let (ok, json, err) = p.run_env(&["worker", "children", "--json"], &lead);
    assert!(ok, "{err}");
    assert!(json.contains("\"name\":\"child\""), "{json}");
    assert!(!json.contains("\"name\":\"grand\""), "{json}");
    let (ok, _, err) = p.run_env(&["worker", "children"], &[("MX_AGENT", "child")]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "restricted",
            "--task",
            "w",
            "--mx-tools",
            "message_parent",
        ],
        &lead,
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(&["worker", "children"], &[("MX_AGENT", "restricted")]);
    assert!(!ok);
    assert!(err.contains("message_children"), "{err}");
}

/// An empty allowlist must survive serialization, the env channel and a
/// restart: the record keeps `[]` and the CLI gate denies every tool.
#[test]
fn mx_tools_none_is_an_explicit_empty_policy() {
    let p = Project::new("policy-none");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "quiet",
        "--task",
        "x",
        "--mx-tools",
        "none",
    ]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"mx_tools\":[]"), "{json}");
    assert!(p.logged().contains("MX_TOOLS none"), "{}", p.logged());

    let env = [("MX_AGENT", "quiet")];
    let (ok, _, err) = p.run_env(&["worker", "list"], &env);
    assert!(!ok);
    assert!(err.contains("mx worker list is not allowed"), "{err}");
    assert!(err.contains("list_workers"), "{err}");
    assert!(err.contains("may use: none"), "{err}");

    let (ok, _, err) = p.run(&["worker", "restart", "quiet"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"mx_tools\":[]"), "{json}");
}

/// The launch wiring must pin the tmux socket for Claude (inside its generated
/// MCP file) and Codex (inline in `-c`), so a non-default `--socket` works.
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
    assert!(!json.contains("bogus"), "{json}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(sessions.contains("mx-keep"), "{sessions}");
}

#[test]
fn restore_skips_a_paused_worker() {
    let p = Project::new("restore-paused");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "pausedw", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "pausedw", "paused"]);
    assert!(ok, "{err}");
    fs::write(p.dir.join("sessions"), "").unwrap();
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}\n{out}");
    assert!(!out.contains("pausedw"), "{out}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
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
    fs::write(p.dir.join("sessions"), "").unwrap();

    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}\n{out}");

    // error, denied, killed and done are terminal: none is recreated.
    for name in ["err", "den", "kil", "don"] {
        assert!(!out.contains(name), "restore recreated {name}: {out}");
    }
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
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
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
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
    assert!(!out.contains("pendw"), "restore reported the pending worker: {out}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(
        !sessions.contains("mx-pendw"),
        "restore created a session for a pending worker: {sessions}"
    );
    assert!(out.contains("runw"), "restore skipped the running control: {out}");
    assert!(sessions.contains("mx-runw"), "{sessions}");
    let on_disk =
        fs::read_to_string(p.dir.join(".mx/workers/pendw.json")).unwrap();
    assert!(
        on_disk.contains("\"status\":\"pending\""),
        "pending record moved: {on_disk}"
    );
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
    fs::write(p.dir.join("sessions"), "").unwrap();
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
        "worker", "spawn", "--name", "migrate", "--approve", "--task", "x",
    ]);
    assert!(ok, "{err}");
    let started = std::time::Instant::now();
    let (ok, out, err) = p.run(&["worker", "wait", "migrate", "--timeout", "2"]);
    let elapsed = started.elapsed();
    assert!(ok, "{err}\n{out}");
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
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "the sweep should end the wait on the first pass: {elapsed:?}"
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
        "worker", "spawn", "--name", "migrate", "--approve", "--task", "x",
    ]);
    assert!(ok, "{err}");
    let dir = p.dir.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default());
        let mut command = Command::new(mx());
        command
            .args(["worker", "deny", "migrate"])
            .current_dir(&dir)
            .env("PATH", &path);
        scrub_worker_env(&mut command);
        command.env("MX_STATE_MODE", "local");
        command.env("MX_STATE_HOME", dir.join("state-home"));
        command.env("HOME", dir.join("test-home"));
        let out = command.output().unwrap();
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
        elapsed < std::time::Duration::from_secs(15),
        "wait did not unblock at deny: {elapsed:?}"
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
        "worker", "spawn", "--name", "migrate", "--approve", "--task", "x",
    ]);
    assert!(ok, "{err}");
    let dir = p.dir.clone();
    let handle = std::thread::spawn(move || {
        let run_mx = |args: &[&str]| {
            let path = format!(
                "{}:{}",
                dir.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let mut command = Command::new(mx());
            command.args(args).current_dir(&dir).env("PATH", &path);
            scrub_worker_env(&mut command);
            command.env("MX_STATE_MODE", "local");
            command.env("MX_STATE_HOME", dir.join("state-home"));
            command.env("HOME", dir.join("test-home"));
            let out = command.output().unwrap();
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
        elapsed < std::time::Duration::from_secs(15),
        "wait did not unblock at approve+done: {elapsed:?}"
    );
}

/// A wedged harness keeps its pane alive and its status `running`, so `wait`
/// blocked on it forever. The pane's last output is the only thing that tells
/// the two apart: past the threshold the `--json` line reads `stalled`, and a
/// tail that names a cause reads `error` without touching `status`.
#[test]
fn a_wedged_worker_is_stalled_in_list_json() {
    let p = Project::new("wedged");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "wedged", "--task", "x"]);
    assert!(ok, "{err}");
    let old = (epoch_secs() - 600).to_string();
    // MX_FAKE_CMD is what the fake tmux reports in the liveness snapshot's
    // command column; without it the column is always the default and the
    // "command not found" diagnosis below would quote the wrong binary.
    let (ok, json, err) = p.run_env(
        &["worker", "list", "--json"],
        &[
            ("MX_FAKE_ACTIVITY", &old),
            ("MX_FAKE_CMD", "definitely-not-installed-mx"),
        ],
    );
    assert!(ok, "{err}");
    assert!(json.contains("\"health\":\"stalled\""), "{json}");
    assert!(json.contains("\"last_output_secs\":"), "{json}");
    // Still running: liveness never rewrites the status.
    assert!(json.contains("\"status\":\"running\""), "{json}");

    // The same worker with tmux reporting a current stamp is healthy.
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"health\":\"ok\""), "{json}");

    // A quiet pane whose tail says the harness binary is missing is an error,
    // and the reason names the command the liveness snapshot reported.
    let (ok, out, err) = p.run_env(
        &["worker", "status", "wedged"],
        &[
            ("MX_FAKE_ACTIVITY", &old),
            ("MX_FAKE_CMD", "definitely-not-installed-mx"),
            (
                "MX_FAKE_PANE",
                "zsh:1: command not found: definitely-not-installed-mx",
            ),
        ],
    );
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("health error"), "{out}");
    assert!(out.contains("definitely-not-installed-mx"), "{out}");
}

/// `deepseek-v4.1-flash-1017` is the case that was reported three times: the
/// provider answers 404 on every request, the pane stays alive, and `list`
/// said `running` with nothing to explain it.
#[test]
fn a_404_tail_is_an_error_without_relabelling_the_worker() {
    let p = Project::new("wedged-404");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "p2-codex", "--task", "x"]);
    assert!(ok, "{err}");
    let old = (epoch_secs() - 900).to_string();
    let tail = "unexpected status 404 Not Found: Provider error 404 \
                {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}} \
                url: http://127.0.0.1:10100/v1/responses";
    let (ok, json, err) = p.run_env(
        &["worker", "list", "--json"],
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
    );
    assert!(ok, "{err}");
    assert!(json.contains("\"health\":\"error\""), "{json}");
    assert!(json.contains("\"status\":\"running\""), "{json}");
    assert!(json.contains("\"last_output_secs\":"), "{json}");

    // The JSON line carries the health word but not the reason; `worker
    // status` is the surface that prints it, and it must name the model the
    // provider rejected so the user knows what to fix.
    let (ok, out, err) = p.run_env(
        &["worker", "status", "p2-codex"],
        &[("MX_FAKE_ACTIVITY", &old), ("MX_FAKE_PANE", tail)],
    );
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("health error"), "{out}");
    assert!(out.contains("deepseek-v4.1-flash-1017"), "{out}");
}

#[test]
fn forget_removes_the_omp_session_directory() {
    let p = Project::new("omp-forget");
    write_omp_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alpha", "--task", "x"]);
    assert!(ok, "{err}");
    let dir = p.dir.join(".mx/omp/sessions/mx-alpha");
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
    let workers = p.dir.join(".mx/workers");
    for entry in fs::read_dir(&workers).unwrap().flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
            fs::remove_file(entry.path()).unwrap();
        }
    }
    let (ok, _, err) = p.run(&["worker", "kill", "orphan", "--forget"]);
    assert!(ok, "{err}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(!sessions.contains("mx-orphan"), "{sessions}");
}

/// `--model` reaches the harness command line and the record, at spawn and on
/// restart; an empty value clears it, and a harness without `model_args`
/// refuses it before a live worker is touched.
#[test]
fn spawn_pins_the_model_on_the_command_line_and_in_the_record() {
    let p = Project::new("model-flag");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "alpha", "--model", "sonnet", "--task", "x",
    ]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("--model sonnet"), "{command}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"model\":\"sonnet\""), "{json}");

    // A harness whose launch command takes no model must refuse the flag
    // instead of silently dropping it.
    let config = p.dir.join(".mx/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("\n[harnesses.plain]\ncommand = \"echo\"\nprompt = \"\"\n");
    fs::write(&config, text).unwrap();
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "beta",
        "--harness",
        "plain",
        "--model",
        "sonnet",
        "--task",
        "y",
    ]);
    assert!(!ok, "a model on a harness without model_args must fail");
    assert!(err.contains("model_args"), "{err}");

    // Restart can change the pin, and the new launch uses it.
    let (ok, _, err) = p.run(&["worker", "restart", "alpha", "--model", "opus"]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("--model opus"), "{command}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"model\":\"opus\""), "{json}");

    // An empty value clears the pin and the launch stops carrying the flag.
    let (ok, _, err) = p.run(&["worker", "restart", "alpha", "--model", ""]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(!command.contains("--model"), "{command}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"model\":\"\""), "{json}");

    // A harness without model_args refuses the option before stopping anything.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "gamma",
        "--harness",
        "plain",
        "--task",
        "z",
    ]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "restart", "gamma", "--model", "sonnet"]);
    assert!(!ok, "a model on a harness without model_args must fail");
    assert!(err.contains("model_args"), "{err}");
}

/// Model discovery: the static list and the command-driven list both answer,
/// and an unknown harness fails loudly.
#[test]
fn models_lists_a_harness_from_its_command_then_its_static_list() {
    let p = Project::new("models-cmd");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["models", "claude", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        r#"{"harness":"claude","models":["sonnet","opus","haiku"]}"#
    );

    let config = p.dir.join(".mx/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.plain]\ncommand = \"echo\"\nprompt = \"\"\n\
         models_command = [\"printf\", \"a\\\\nb\\\\n\"]\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "plain"]);
    assert!(ok, "{err}");
    assert_eq!(out, "a\nb\n");

    let (ok, _, err) = p.run(&["models", "nope"]);
    assert!(!ok);
    assert!(err.contains("nope"), "{err}");
}

/// A harness that prints its catalog as JSON declares the key to collect;
/// `enabled = false` removes a harness from spawn and from `mx doctor`.
#[test]
fn models_reads_a_json_catalog_and_a_disabled_harness_is_gone() {
    let p = Project::new("models-json");
    write_config(&p.dir);
    let config = p.dir.join(".mx/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.jsony]\ncommand = \"echo\"\nprompt = \"\"\n\
         models_command = [\"printf\", \"{\\\"models\\\":[{\\\"selector\\\":\\\"a/1\\\"},{\\\"selector\\\":\\\"b/2\\\"}]}\"]\n\
         models_json_key = \"selector\"\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "jsony", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), r#"{"harness":"jsony","models":["a/1","b/2"]}"#);

    // A catalog printed as one array under the key (fx's `ids`) reads in
    // order, not as nothing.
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.arrayy]\ncommand = \"echo\"\nprompt = \"\"\n\
         models_command = [\"printf\", \"{\\\"kind\\\":\\\"models\\\",\\\"ids\\\":[\\\"a/1\\\",\\\"b/2\\\"]}\"]\n\
         models_json_key = \"ids\"\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "arrayy", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), r#"{"harness":"arrayy","models":["a/1","b/2"]}"#);

    // Disabling the default harness makes the bare spawn fail loudly rather
    // than fall back to a harness the machine cannot run. The default moves to
    // an enabled harness first: a config whose default harness is disabled is
    // rejected outright by config::normalize.
    let mut text = fs::read_to_string(&config).unwrap();
    text = text.replace("[harnesses.claude]", "[harnesses.claude]\nenabled = false");
    text = text.replace(
        "default_harness = \"claude\"",
        "default_harness = \"codex\"",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok || !err.is_empty());
    assert!(!out.contains("claude"), "{out}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "d",
        "--harness",
        "claude",
        "--task",
        "x",
    ]);
    assert!(!ok, "a disabled harness must not spawn");
    assert!(err.contains("claude"), "{err}");
}

/// A harness that prints a table is read by column: the header row is dropped
/// and only the model field is kept.
#[test]
fn models_reads_a_table_by_column() {
    let p = Project::new("models-table");
    write_config(&p.dir);
    let config = p.dir.join(".mx/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.tabled]\ncommand = \"echo\"\nprompt = \"\"\n\
         models_command = [\"printf\", \"provider  model  context\\\\novh-proxy  kilo:a/free  1.0M\\\\novh-proxy  kilo:b/free  256K\\\\n\"]\n\
         models_column = 2\n\
         models_skip_lines = 1\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "tabled", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        r#"{"harness":"tabled","models":["kilo:a/free","kilo:b/free"]}"#
    );
}

/// A `models_command` that exits non-zero is a hard error: its stderr is
/// surfaced, not swallowed into an empty list.
#[test]
fn models_command_failure_is_an_error_with_stderr() {
    let p = Project::new("models-fail");
    write_config(&p.dir);
    let config = p.dir.join(".mx/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.boom]\ncommand = \"echo\"\nprompt = \"\"\n\
         models = [\"fallback\"]\n\
         models_command = [\"sh\", \"-c\", \"echo kaboom >&2; exit 3\"]\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, _, err) = p.run(&["models", "boom"]);
    assert!(!ok, "a failing models_command must fail the command");
    assert!(err.contains("kaboom"), "stderr must be surfaced: {err}");
}

/// A `models_command` that prints nothing falls back to the static `models`
/// list rather than reporting an empty catalog.
#[test]
fn models_command_with_no_output_falls_back_to_static_list() {
    let p = Project::new("models-quiet");
    write_config(&p.dir);
    let config = p.dir.join(".mx/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.quiet]\ncommand = \"echo\"\nprompt = \"\"\n\
         models = [\"static1\", \"static2\"]\n\
         models_command = [\"true\"]\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "quiet", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        r#"{"harness":"quiet","models":["static1","static2"]}"#
    );
}

/// A `models_json_key` whose command prints unparsable JSON collects nothing,
/// so the static `models` list answers instead of an empty catalog.
#[test]
fn models_json_key_on_unparsable_output_falls_back_to_static_list() {
    let p = Project::new("models-badjson");
    write_config(&p.dir);
    let config = p.dir.join(".mx/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.badjson]\ncommand = \"echo\"\nprompt = \"\"\n\
         models = [\"fb1\", \"fb2\"]\n\
         models_command = [\"printf\", \"not json {{{\"]\n\
         models_json_key = \"selector\"\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "badjson", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        r#"{"harness":"badjson","models":["fb1","fb2"]}"#
    );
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
    let record = fs::read_dir(p.dir.join(".mx/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = p.dir.join(".mx/status").join(format!("{stem}.status"));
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
    let record = fs::read_dir(p.dir.join(".mx/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            fs::read_to_string(path).is_ok_and(|text| text.contains("\"chank\""))
        })
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = p.dir.join(".mx/status").join(format!("{stem}.status"));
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
/// `paused` revive only through an explicit restart, `denied`/`killed`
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
        let on_disk = fs::read_to_string(p.dir.join(".mx/workers").join(format!("{name}.json")))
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

/// `mx worker children` took no name, so the only parent it could ever list
/// was the caller's: a human at the orchestrator prompt had no way to ask for
/// another worker's subtree while `message_children(parent=…)` could. The name
/// is optional, the default is still the caller, and the walk is the one the
/// MCP tool already uses.
#[test]
fn worker_children_named_parent_reaches_a_grandchild() {
    let p = Project::new("children-named");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &lead,
    );
    assert!(ok, "{err}");
    let child = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "grand", "--task", "z"],
        &child,
    );
    assert!(ok, "{err}");

    // From the orchestrator: no MX_AGENT to infer, the name carries the read.
    let (ok, json, err) = p.run(&["worker", "children", "lead", "--json", "--depth", "2"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"name\":\"child\""), "{json}");
    assert!(json.contains("\"name\":\"grand\""), "{json}");

    // One hop is still the direct children.
    let (ok, json, err) = p.run(&["worker", "children", "lead", "--json"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"name\":\"child\""), "{json}");
    assert!(!json.contains("\"name\":\"grand\""), "{json}");

    // The human form takes the name too.
    let (ok, out, err) = p.run(&["worker", "children", "lead", "--depth", "2"]);
    assert!(ok, "{err}");
    assert!(out.contains("grand"), "{out}");

    // A name nobody owns is a typo, not an empty tree.
    let (ok, _, err) = p.run(&["worker", "children", "nobody"]);
    assert!(!ok);
    assert!(err.contains("unknown worker `nobody`"), "{err}");

    // One name only, and the usage line says so.
    let (ok, _, err) = p.run(&["worker", "children", "lead", "child"]);
    assert!(!ok);
    assert!(err.contains("mx worker children [NAME]"), "{err}");

    // Without a name and without an identity the old error stays.
    let (ok, _, err) = p.run(&["worker", "children"]);
    assert!(!ok);
    assert!(err.contains("needs MX_AGENT or MX_WORKER"), "{err}");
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

/// Reading a status is not writing one: a `parent-only` worker holds exactly
/// `message_parent` and no `set_worker_status`, and `mx worker status NAME`
/// must still answer it. The write form stays gated.
#[test]
fn reading_a_status_is_not_gated_by_the_status_policy() {
    let p = Project::new("status-read-policy");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "child",
        "--task",
        "y",
        "--mx-tools",
        "message_parent",
    ]);
    assert!(ok, "{err}");
    let child = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];

    let (ok, out, err) = p.run_env(&["worker", "status", "lead"], &child);
    assert!(ok, "a read is not a write: {err}");
    assert!(out.contains("lead"), "{out}");

    let (ok, _, err) = p.run_env(&["worker", "status", "lead", "done"], &child);
    assert!(!ok);
    assert!(err.contains("set_worker_status"), "{err}");
}

/// A harness that exits the instant it is launched must be reported as a
/// spawn failure, not recorded as a live worker. The fake reports
/// `pane_dead=1` for an *existing* session only when `MX_FAKE_PANE_DEAD` is
/// set, which is what a real instantly-exiting harness looks like on the
/// first liveness sample; without the knob the session is always alive and
/// this guard (src/tmux.rs, the "harness exited immediately" branch) is
/// unreachable from a test.
#[test]
fn spawn_reports_a_harness_that_exits_immediately() {
    let p = Project::new("pane-dead");
    write_config(&p.dir);
    let envs = [("MX_FAKE_PANE_DEAD", "1")];
    let (ok, _, err) = p.run_env(&["worker", "spawn", "--name", "dead", "--task", "x"], &envs);
    assert!(!ok, "spawn of an instantly-exiting harness must fail");
    assert!(
        err.contains("harness exited immediately"),
        "expected the exited-immediately diagnostic, got: {err}"
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"dead\""), "{json}");
}

/// A `running` worker whose pane has been quiet past
/// `general.idle_timeout_secs` is surfaced as `waiting` by `list`, without the
/// persisted status changing: the on-disk record still says `running`.
#[test]
fn idle_timeout_surfaces_a_stuck_worker_as_waiting() {
    let p = Project::new("idle");
    write_config(&p.dir);
    // Turn the idle check on with a 1 s threshold.
    let cfg = fs::read_to_string(p.dir.join(".mx/config.toml")).unwrap();
    let cfg = cfg.replacen("[general]\n", "[general]\nidle_timeout_secs = 1\n", 1);
    fs::write(p.dir.join(".mx/config.toml"), cfg).unwrap();
    let (ok, _, err) = p.run(&["spawn", "--name", "stuck", "--task", "x"]);
    assert!(ok, "{err}");

    // A worker whose pane just wrote is not idle, even with the check on. Pin
    // the activity stamp to "now" explicitly rather than relying on the
    // spawn->list gap staying under the 1 s threshold, so a slow/loaded
    // machine cannot flip this to idle and flake the test.
    let fresh = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs())
    .to_string();
    let (_, out, err) = p.run_env(
        &["worker", "list", "--json"],
        &[("MX_FAKE_ACTIVITY", &fresh)],
    );
    assert!(out.contains("\"idle\":false"), "{out} {err}");

    // Re-run with the pane reporting activity from the distant past, so the
    // activity clock is well past the 1 s threshold.
    let old = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 10_000)
        .to_string();
    let (_, json, err) = p.run_env(&["worker", "list", "--json"], &[("MX_FAKE_ACTIVITY", &old)]);
    assert!(json.contains("\"idle\":true"), "{json} {err}");
    assert!(
        json.contains("\"status\":\"waiting\""),
        "derived waiting missing: {json}"
    );
    // The persisted record is untouched: still running on disk. The file name
    // is a slug plus a hash, so read the single record in the directory.
    let workers = p.dir.join(".mx/workers");
    let record = fs::read_to_string(
        fs::read_dir(&workers)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|path| path.extension().is_some_and(|e| e == "json"))
            .expect("a worker record"),
    )
    .unwrap();
    assert!(record.contains("\"status\": \"running\""), "{record}");
}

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

/// The guard is about the caller's own session only: a worker may still close
/// a sibling, which is what a supervised fan-out does when it cleans up.
#[test]
fn kill_still_closes_another_worker() {
    let p = Project::new("kill-sibling");
    write_config(&p.dir);
    for name in ["lead", "other"] {
        let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
        assert!(ok, "{err}");
    }
    let (ok, out, err) = p.run_env(&["worker", "kill", "other"], &[("MX_WORKER", "lead")]);
    assert!(ok, "{err}");
    assert!(out.contains("other closed"), "{out}");
}

/// `maybe_retry_turn_failure` is the state machine that ends a provider-down
/// loop: a live worker whose pane keeps printing `turn failed` must, once its
/// retry budget is spent, be persisted as `status = "error"` and leave an
/// abandon line in `mx log`. A regression in the gate or the `registry::update`
/// save would leave the worker `running` forever — the exact bug this fixes.
///
/// `turn_retry_max = 0` disables the retry, so the first sighting is already
/// exhausted and one `worker list` drives the whole transition: the budget is
/// per-process and never persisted, so a larger max could not reach the cap
/// across separate CLI invocations.
#[test]
fn a_turn_failure_loop_ends_in_error_status_and_a_log_line() {
    let p = Project::new("turn-retry");
    write_config(&p.dir);
    // Spend the whole retry budget on the first sighting.
    let cfg = fs::read_to_string(p.dir.join(".mx/config.toml")).unwrap();
    let cfg = cfg.replacen("[general]\n", "[general]\nturn_retry_max = 0\n", 1);
    fs::write(p.dir.join(".mx/config.toml"), cfg).unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "wedged", "--task", "x"]);
    assert!(ok, "{err}");

    // The pane keeps printing the provider-down signature the harness retries.
    let (ok, json, err) = p.run_env(
        &["worker", "list", "--json"],
        &[("MX_FAKE_PANE", "turn failed: 503 all providers failed")],
    );
    assert!(ok, "{err}");
    assert!(json.contains("\"status\":\"error\""), "{json}");
    assert!(json.contains("\"health\":\"error\""), "{json}");

    // The abandon line reached the project log, naming the worker and the cause.
    let (ok, out, err) = p.run(&["log"]);
    assert!(ok, "{err}");
    assert!(out.contains("wedged turn failed"), "{out}");
    assert!(out.contains("giving up after"), "{out}");

    // A clean pane leaves a fresh worker running: the transition is the
    // failure, not the refresh pass.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "healthy", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let healthy = json.split("\"name\":\"healthy\"").nth(1).unwrap();
    assert!(healthy.contains("\"status\":\"running\""), "{healthy}");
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
    let record = fs::read_dir(p.dir.join(".mx/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = p.dir.join(".mx/status").join(format!("{stem}.status"));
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

/// END-TO-END lifecycle contract: one worker driven through
/// `spawn` → `list --json` → `send` → `status` → `kill` → `restore`, pinning
/// the tmux argv and the JSON record shape at each step.
///
/// It also pins two documented fail-soft invariants inside the same flow: a
/// terminal (`done`) record is never recreated by `restore`, and a `send` from
/// a read-only caller — one that cannot take the registry lock — still reaches
/// the pane but queues its log line in the caller's own maildrop instead of the
/// shared message log.
#[test]
fn end_to_end_lifecycle_contract() {
    let p = Project::new("e2e-lifecycle");
    // `status_hint` on plus an `orchestrator_session` make the spawn emit both
    // the status-right hint and the prefix return-key binding, so the argv
    // contract covers all three post-session touches (hint, return-key, launch).
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        r#"
[general]
default_harness = "claude"
session_prefix = "mx-"
status_hint = true
orchestrator_session = "work"

[harnesses.claude]
label = "Claude Code"
command = "echo"
args = ["--fake"]
prompt = "{task}"
"#,
    )
    .unwrap();

    // --- spawn: the argv a worker's session is built from -------------------
    let (ok, out, err) = p.run(&["worker", "spawn", "--name", "main", "--task", "build it"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx-main"), "{out}");
    let log = p.logged();
    assert!(
        log.contains("new-session -d -s mx-main -c"),
        "spawn argv: {log}"
    );
    assert!(
        log.contains("set-option -t =mx-main: status-right"),
        "status hint missing: {log}"
    );
    assert!(
        log.contains("bind-key -T prefix O run-shell")
            && log.contains("switch-client -t =#{@mx_return}"),
        "return-key binding missing: {log}"
    );
    assert!(
        log.contains("set-option -t =mx-main: @mx_return work"),
        "per-session return target missing: {log}"
    );
    assert!(
        log.contains("respawn-pane -k -t =mx-main:"),
        "the harness is launched by respawn-pane: {log}"
    );

    // A live worker (restore's positive control), a done one (the fail-soft
    // invariant) and the read-only caller used further down.
    spawn_one(&p, "live");
    spawn_one(&p, "donew");
    spawn_one(&p, "sender");
    let (ok, _, err) = p.run(&["worker", "status", "donew", "done"]);
    assert!(ok, "{err}");

    // --- list --json: the record shape --------------------------------------
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(json.trim().starts_with('['), "a JSON array: {json}");
    let main = json.split("\"name\":\"main\"").nth(1).expect("main record");
    assert!(main.contains("\"session\":\"mx-main\""), "{main}");
    assert!(main.contains("\"status\":\"running\""), "{main}");
    assert!(main.contains("\"parent\":\"\""), "{main}");
    assert!(main.contains("\"depth\":0"), "{main}");
    assert!(main.contains("\"task\":\"build it\""), "{main}");
    assert!(main.contains("\"socket\":"), "{main}");

    // --- send: the text, then a separate Enter with a measured gap ----------
    let stamps = |dir: &Path| -> Vec<String> {
        fs::read_to_string(dir.join("stamps.log"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    };
    let (ok, _, err) = p.run(&["worker", "send", "main", "status?"]);
    assert!(ok, "{err}");
    assert!(
        p.logged().contains("send-keys -t =mx-main: -l -- status?"),
        "{}",
        p.logged()
    );
    let lines = stamps(&p.dir);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("status?"), "{lines:?}");
    assert!(lines[1].ends_with("Enter"), "{lines:?}");

    // --- status: the read form names the worker and its state ---------------
    let (ok, out, err) = p.run(&["worker", "status", "main"]);
    assert!(ok, "{err}");
    assert!(out.contains("main running ("), "{out}");

    // --- fail-soft: a read-only caller's send queues in its maildrop --------
    // `.mx` read-only to the caller: the registry lock (in `.mx`) cannot be
    // taken and the shared message log (in `.mx/workers`) cannot be written, so
    // the text is typed into the pane but the log line is queued beside the
    // caller's own OUTBOX (`sandbox/sender/MESSAGES.jsonl`) for the host to
    // drain, never written to the shared message log.
    let state = p.dir.join(".mx");
    let workers = state.join("workers");
    // The lock file already exists (an earlier spawn created it) and is itself
    // writable, so opening it would succeed whatever the directory mode says.
    // Remove it while `.mx` is still writable, then lock creation fails.
    let _ = fs::remove_file(state.join("workers.lock"));
    fs::set_permissions(&state, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&workers, fs::Permissions::from_mode(0o555)).unwrap();
    // The read-only send targets `live`, which has no message log yet: creating
    // one in the read-only `workers` dir fails, so the line is queued instead.
    let sender_env = [("MX_AGENT", "sender")];
    let (ok, _, err) = p.run_env(
        &["worker", "send", "live", "queued while read-only"],
        &sender_env,
    );
    fs::set_permissions(&workers, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(ok, "a read-only send must still succeed: {err}");
    assert!(
        p.logged()
            .lines()
            .any(|l| l.starts_with("send-keys") && l.contains("queued while read-only")),
        "the read-only send never reached the pane: {}",
        p.logged()
    );
    let maildrop = p.dir.join("sandbox/sender/MESSAGES.jsonl");
    let queued = fs::read_to_string(&maildrop)
        .unwrap_or_else(|e| panic!("no maildrop at {}: {e}", maildrop.display()));
    assert!(queued.contains("queued while read-only"), "{queued}");
    assert!(queued.contains("\"from\":\"sender\""), "{queued}");

    // --- kill: the session is closed and the record marked killed -----------
    let (ok, _, err) = p.run(&["worker", "kill", "main"]);
    assert!(ok, "{err}");
    assert!(
        p.logged().contains("kill-session -t =mx-main"),
        "{}",
        p.logged()
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    let main = json.split("\"name\":\"main\"").nth(1).expect("main record");
    assert!(main.contains("\"status\":\"killed\""), "{main}");

    // --- restore: a reboot wiped every session; only the live ones return ---
    fs::write(p.dir.join("sessions"), "").unwrap();
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}\n{out}");
    // Positive control: the running workers are recreated.
    assert!(out.contains("live"), "{out}");
    assert!(out.contains("sender"), "{out}");
    // Fail-soft: the killed and the done records are terminal, never respawned.
    assert!(
        !out.contains("main"),
        "restore recreated the killed worker: {out}"
    );
    assert!(
        !out.contains("donew"),
        "restore recreated the done worker: {out}"
    );
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(sessions.contains("mx-live"), "{sessions}");
    assert!(sessions.contains("mx-sender"), "{sessions}");
    assert!(!sessions.contains("mx-main"), "{sessions}");
    assert!(!sessions.contains("mx-donew"), "{sessions}");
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
