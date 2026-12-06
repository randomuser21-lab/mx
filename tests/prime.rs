mod common;

use common::*;
use std::fs;
#[test]
fn omp_spawn_isolates_sessions_and_restart_resumes() {
    let p = Project::new("omp-restart");
    write_omp_config(&p.dir);
    let original = "carry out the original task";
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alpha", "--task", original]);
    assert!(ok, "{err}");

    let alpha_dir = p.dir.join(".mx/omp/sessions/mx-alpha");
    assert!(alpha_dir.is_dir(), "OMP session directory was not created");
    let first = respawn_commands(&p.logged());
    assert_eq!(first.len(), 1, "{:?}", first);
    assert!(first[0].contains("--session-dir"), "{}", first[0]);
    assert!(
        first[0].contains(alpha_dir.to_str().unwrap()),
        "{}",
        first[0]
    );
    assert!(!first[0].contains("--continue"), "{}", first[0]);

    let (ok, _, err) = p.run(&["worker", "restart", "alpha"]);
    assert!(ok, "{err}");
    let commands = respawn_commands(&p.logged());
    let resumed = commands.last().unwrap();
    assert!(resumed.contains("--continue"), "{}", resumed);
    assert!(!resumed.contains(original), "{}", resumed);
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        json.contains(&format!("\"task\":\"{}\"", original)),
        "{json}"
    );

    let (ok, _, err) = p.run(&["worker", "restart", "alpha", "--fresh"]);
    assert!(ok, "{err}");
    let commands = respawn_commands(&p.logged());
    assert!(!commands.last().unwrap().contains("--continue"));

    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "beta", "--task", original]);
    assert!(ok, "{err}");
    let beta_dir = p.dir.join(".mx/omp/sessions/mx-beta");
    assert!(beta_dir.is_dir());
    assert_ne!(alpha_dir, beta_dir);
    let commands = respawn_commands(&p.logged());
    assert!(commands
        .last()
        .unwrap()
        .contains(beta_dir.to_str().unwrap()));
}

#[test]
fn prime_spawn_records_the_session_and_restart_resumes_it() {
    let mut p = Project::new("prime-spawn");
    write_prime_config(&p.dir);
    // The fake daemon does not write transcripts; restart needs a real file
    // to pass the durable-identity check.
    fs::write(p.dir.join("sess-1.jsonl"), "{}").unwrap();
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-1", &p.dir, &created, "working")
    );
    p.with_prime(&sessions, &sessions);

    let (ok, out, err) = p.run(&["worker", "spawn", "--name", "p", "--task", "do the task"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx-p"), "{out}");
    assert!(
        p.prime_logged().contains("sessions --json"),
        "{}",
        p.prime_logged()
    );
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"prime_session_id\":\"sess-1\""), "{json}");
    assert!(json.contains("\"prime_session_file\""), "{json}");

    let (ok, _, err) = p.run(&["worker", "restart", "p"]);
    assert!(ok, "{err}");
    let log = p.prime_logged();
    assert!(log.contains("sessions --json"), "{log}");
    let commands = respawn_commands(&p.logged());
    let resumed = commands.last().unwrap();
    assert!(resumed.contains("--resume"), "{resumed}");
    assert!(resumed.contains("sess-1.jsonl"), "{resumed}");
    assert!(!resumed.contains("do the task"), "{resumed}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"task\":\"do the task\""), "{json}");
    assert!(json.contains("\"prime_session_id\":\"sess-1\""), "{json}");
}

#[test]
fn prime_restore_resumes_and_falls_back_when_the_file_is_gone() {
    let mut p = Project::new("prime-restore");
    write_prime_config(&p.dir);
    fs::write(p.dir.join("sess-2.jsonl"), "{}").unwrap();
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-2", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "r", "--task", "first task"]);
    assert!(ok, "{err}");
    let file = p.dir.join("sess-2.jsonl");
    // Simulate a reboot: drop the tmux session from the fake server.
    fs::write(p.dir.join("sessions"), "").unwrap();
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}");
    assert!(out.contains("restored"), "{out}");
    let commands = respawn_commands(&p.logged());
    let resumed = commands.last().unwrap();
    assert!(resumed.contains("--resume"), "{resumed}");
    assert!(resumed.contains("sess-2.jsonl"), "{resumed}");
    assert!(!resumed.contains("first task"), "{resumed}");

    fs::remove_file(&file).unwrap();
    fs::write(p.dir.join("sessions"), "").unwrap();
    // A deleted transcript also leaves the resident roster.
    p.with_prime("{\"sessions\":[]}", "{\"sessions\":[]}");
    let (ok, _, err) = p.run(&["restore"]);
    assert!(ok, "{err}");
    let commands = respawn_commands(&p.logged());
    let fresh = commands.last().unwrap();
    assert!(!fresh.contains("--resume"), "{fresh}");
    assert!(fresh.contains("first task"), "{fresh}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"prime_session_id\":\"sess-2\""), "{json}");
}

#[test]
fn prime_kill_stops_the_resident_session_before_the_pane() {
    let mut p = Project::new("prime-kill");
    write_prime_config(&p.dir);
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-3", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "k", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "kill", "k"]);
    assert!(ok, "{err}");
    let log = p.prime_logged();
    assert!(log.contains("stop active-sess-3"), "{log}");
    // The fake scripts write one shared journal so ordering is observable
    // without relying on two independent log files' timestamps.
    let timeline = p.timeline();
    let stop_at = timeline.find("stop active-sess-3").unwrap();
    let kill_at = timeline.find("tmux kill-session").unwrap();
    assert!(stop_at < kill_at, "{timeline}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"killed\""), "{json}");
}

#[test]
fn prime_kill_failure_keeps_the_record_and_pane() {
    let mut p = Project::new("prime-kill-fail");
    write_prime_config(&p.dir);
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-4", &p.dir, &created, "working")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "f", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(&["worker", "kill", "f"], &[("PRIME_STOP_FAIL", "1")]);
    assert!(!ok, "kill should fail when stop fails");
    assert!(err.contains("stop"), "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"running\""), "{json}");
    let sessions_state = fs::read_to_string(p.dir.join("sessions")).unwrap_or_default();
    assert!(sessions_state.contains("mx-f"), "{sessions_state}");
}

#[test]
fn prime_kill_forget_stops_and_keeps_the_transcript() {
    let mut p = Project::new("prime-forget");
    write_prime_config(&p.dir);
    fs::write(p.dir.join("sess-5.jsonl"), "{}").unwrap();
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-5", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "g", "--task", "x"]);
    assert!(ok, "{err}");
    let transcript = p.dir.join("sess-5.jsonl");
    assert!(transcript.is_file());
    let (ok, _, err) = p.run(&["worker", "kill", "g", "--forget"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"g\""), "{json}");
    assert!(p.prime_logged().contains("stop active-sess-5"));
    assert!(transcript.is_file(), "--forget must keep the transcript");
}

#[test]
fn prime_status_comes_from_the_daemon_with_a_tmux_fallback() {
    let mut p = Project::new("prime-status");
    write_prime_config(&p.dir);
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-6", &p.dir, &created, "working")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "s", "--task", "x"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["list", "--json"]);
    assert!(json.contains("\"status\":\"running\""), "{json}");

    let idle = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-6", &p.dir, &created, "idle")
    );
    p.with_prime(&idle, &idle);
    let (_, json, _) = p.run(&["list", "--json"]);
    assert!(json.contains("\"status\":\"waiting\""), "{json}");

    // The pane is still alive in this fixture, but an archived row means the
    // session is stopped and resumable, not running.
    let archived = format!(
        r#"{{"sessions":[{{"sessionId":"sess-6","sessionFile":"{}","cwd":"{}","lifecycle":"archived","activity":"idle","isStreaming":false,"attachedClients":0}}]}}"#,
        p.dir.join("sess-6.jsonl").display(),
        p.dir.display()
    );
    p.with_prime("{\"sessions\":[]}", &archived);
    let (_, json, _) = p.run(&["list", "--json"]);
    assert!(json.contains("\"status\":\"paused\""), "{json}");
}

#[test]
fn prime_session_without_a_pane_is_still_running() {
    let mut p = Project::new("prime-pane");
    write_prime_config(&p.dir);
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-7", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "t", "--task", "x"]);
    assert!(ok, "{err}");
    fs::write(p.dir.join("sessions"), "").unwrap();
    let working = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-7", &p.dir, &created, "working")
    );
    p.with_prime(&working, &working);
    let (_, json, _) = p.run(&["list", "--json"]);
    assert!(json.contains("\"status\":\"running\""), "{json}");

    // With no resident row and no pane, the durable session is simply exited.
    p.with_prime("{\"sessions\":[]}", "{\"sessions\":[]}");
    let (_, json, _) = p.run(&["list", "--json"]);
    assert!(json.contains("\"status\":\"exited\""), "{json}");
}

/// Two Prime aliases can drive two different daemons. Refreshing the record
/// must query the alias's own CLI, not the first Prime-like entry in config.
#[test]
fn prime_alias_refreshes_from_its_own_daemon() {
    let mut p = Project::new("prime-alias");
    // Built-in prime points at a binary that does not exist; the alias is the
    // one that owns this worker.
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        r#"
[general]
default_harness = "prime"
session_prefix = "mx-"
status_hint = false
brief = false

[harnesses.prime]
label = "Prime Agent"
command = "prime-agent-missing"
args = []
prompt = "{task}"
brief_args = []
resume_args = ["--resume", "{prime_session_file}"]

[harnesses.prime-fast]
label = "Prime fast"
command = "prime-agent"
args = []
prompt = "{task}"
brief_args = []
resume_args = ["--resume", "{prime_session_file}"]
 "#,
    )
    .unwrap();
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("alias-1", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "fast",
        "--harness",
        "prime-fast",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}\n{out}");
    // A Prime session outlives its client pane. Without the pane, only the
    // daemon roster can say the worker is still alive; reading the built-in
    // prime CLI (which is missing) reports it as exited.
    fs::write(p.dir.join("sessions"), "").unwrap();
    // Publish a busy row: a resident working session is "running" no matter
    // the pane, and only the alias daemon reports it.
    let busy = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("alias-1", &p.dir, &created, "working")
    );
    p.with_prime(&busy, &busy);
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let row = json
        .split("{\"name\":\"fast\"")
        .nth(1)
        .unwrap_or_else(|| panic!("fast missing: {json}"));
    // The alias daemon is reachable, so the worker must not be reported as
    // exited just because the built-in prime CLI is missing.
    assert!(row.contains("\"status\":\"running\""), "{row}");
    assert!(
        p.prime_logged().contains("sessions --json"),
        "{}",
        p.prime_logged()
    );
}

#[test]
fn prime_wait_does_not_finish_while_the_session_is_busy() {
    let mut p = Project::new("prime-wait");
    write_prime_config(&p.dir);
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-8", &p.dir, &created, "working")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "w", "--task", "x"]);
    assert!(ok, "{err}");
    fs::write(p.dir.join("sessions"), "").unwrap();
    let (ok, out, err) = p.run(&["worker", "wait", "w", "--timeout", "1"]);
    assert!(ok, "{err}");
    assert!(out.contains("pending: w"), "{out}");

    let idle = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-8", &p.dir, &created, "idle")
    );
    p.with_prime(&idle, &idle);
    // Prime idle settling is opt-in for a named wait, and even then the
    // worker only ends the wait early - it is still pending, not finished.
    let (ok, out, err) = p.run(&["worker", "wait", "w", "--idle", "--timeout", "8"]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: none"), "{out}");
    assert!(out.contains("pending: w"), "{out}");
    assert!(out.contains("w (idle)="), "{out}");
}

#[test]
fn prime_status_falls_back_to_tmux_when_the_roster_fails() {
    let mut p = Project::new("prime-status-fail");
    write_prime_config(&p.dir);
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-9", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "z", "--task", "x"]);
    assert!(ok, "{err}");
    // Corrupt both roster commands; the pane is still live in the fake tmux,
    // so the status stored at spawn must be preserved rather than guessed.
    let catalog = p.dir.join("prime-catalog.json");
    fs::write(&catalog, "not json").unwrap();
    let sessions_file = p.dir.join("prime-sessions.json");
    fs::write(&sessions_file, "not json").unwrap();
    let (ok, out, err) = p.run(&["list", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"status\":\"running\""), "{out}");
    assert!(
        err.contains("Prime Agent session roster unavailable"),
        "{err}"
    );
}

/// A Prime CLI that hangs past CLI_TIMEOUT while a helper it spawned keeps the
/// stdout/stderr pipe open must not wedge the refresh thread. The whole process
/// group is killed at the deadline, so `list` returns promptly instead of
/// blocking on an unbounded reader join until the helper exits.
#[test]
fn prime_timeout_kills_the_group_and_does_not_hang() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    let mut p = Project::new("prime-timeout");
    write_prime_config(&p.dir);
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-timeout", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "to", "--task", "x"]);
    assert!(ok, "{err}");

    // Replace the fake CLI: on `sessions` it spawns a helper that inherits the
    // pipe and then hangs. Killing only the direct child leaves the helper
    // holding the pipe, so an unbounded join would block ~30s.
    let fake = p.dir.join("prime-agent");
    let script = format!(
        r#"#!/bin/sh
echo "$@" >> {log}
case "$1" in
  sessions)
    if [ -n "$PRIME_HANG" ]; then
      sleep 30 &
      sleep 30
    fi
    cat {sessions} ;;
  list) cat {catalog} ;;
  stop) echo "stopped $2" >> {log} ;;
  *) exit 0 ;;
esac
"#,
        log = shell_quote(&p.prime_log.display().to_string()),
        sessions = shell_quote(&p.dir.join("prime-sessions.json").display().to_string()),
        catalog = shell_quote(&p.dir.join("prime-catalog.json").display().to_string()),
    );
    fs::write(&fake, script).unwrap();
    let mut perms = fs::metadata(&fake).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake, perms).unwrap();

    let start = Instant::now();
    let (ok, _, err) = p.run_env(&["list", "--json"], &[("PRIME_HANG", "1")]);
    let elapsed = start.elapsed();
    assert!(ok, "{err}");
    // CLI_TIMEOUT is 2s; the fake helper sleeps 30s. A bounded return is well
    // under 10s; the old unbounded join would take ~30s.
    assert!(
        elapsed.as_secs() < 10,
        "list hung for {elapsed:?} instead of returning after the timeout"
    );
}

/// A Prime CLI that exits 0 promptly but leaves a helper holding the stdout/
/// stderr pipe open must not wedge the refresh thread either. The child is
/// reaped successfully, so the timeout branch never runs; the success-path join
/// must still be bounded, or `list` blocks until the helper exits (~30s).
#[test]
fn prime_success_with_lingering_helper_does_not_hang() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    let mut p = Project::new("prime-lingering");
    write_prime_config(&p.dir);
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("sess-ling", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, _, err) = p.run(&["spawn", "--name", "lg", "--task", "x"]);
    assert!(ok, "{err}");

    // Replace the fake CLI: on `sessions` it spawns a helper that inherits the
    // pipe and then exits 0 itself. Killing the group is wrong here (the helper
    // stands in for a resident daemon that must survive), so the success path
    // must bound its reader joins instead.
    let fake = p.dir.join("prime-agent");
    let script = format!(
        r#"#!/bin/sh
echo "$@" >> {log}
case "$1" in
  sessions)
    if [ -n "$PRIME_LINGER" ]; then
      sleep 30 &
    fi
    cat {sessions} ;;
  list) cat {catalog} ;;
  stop) echo "stopped $2" >> {log} ;;
  *) exit 0 ;;
esac
"#,
        log = shell_quote(&p.prime_log.display().to_string()),
        sessions = shell_quote(&p.dir.join("prime-sessions.json").display().to_string()),
        catalog = shell_quote(&p.dir.join("prime-catalog.json").display().to_string()),
    );
    fs::write(&fake, script).unwrap();
    let mut perms = fs::metadata(&fake).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake, perms).unwrap();

    let start = Instant::now();
    let (ok, _, err) = p.run_env(&["list", "--json"], &[("PRIME_LINGER", "1")]);
    let elapsed = start.elapsed();
    assert!(ok, "{err}");
    // The lingering helper sleeps 30s; a bounded success-path join returns in
    // well under 10s. The old unbounded join would take ~30s.
    assert!(
        elapsed.as_secs() < 10,
        "list hung for {elapsed:?} on a lingering helper instead of returning promptly"
    );
}
