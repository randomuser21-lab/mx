//! Worker lifecycle events, `mx worker watch`, and the on_worker_finish hook.

mod common;

use common::*;
use std::fs;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn add_finish_hook(p: &Project) -> std::path::PathBuf {
    let log = p.dir.join("hook.log");
    let script = p.dir.join("hook.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s|%s\\n' \"$MX_WORKER_NAME\" \"$MX_WORKER_STATUS\" \"$MX_WORKER_DIR\" \"$MX_WORKER_REPORT\" >> {}\n",
            shell_quote(&log.display().to_string())
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    let config = p.dir.join(".mx/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[notifications]\non_worker_finish = {}\n",
        toml_escape_lit(&script.display().to_string())
    ));
    fs::write(&config, text).unwrap();
    log
}

fn event_lines(p: &Project) -> Vec<String> {
    fs::read_to_string(p.dir.join(".mx/events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn wait_for_hook(log: &std::path::Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = fs::read_to_string(log).unwrap_or_default();
        if !text.trim().is_empty() {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "on_worker_finish hook did not write its log"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn spawn_watch_child(p: &Project, args: &[&str]) -> Child {
    let path = format!(
        "{}:{}",
        p.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(mx());
    command.args(args).current_dir(&p.dir).env("PATH", path);
    scrub_worker_env(&mut command);
    command.env("MX_STATE_MODE", "local");
    command.env("MX_STATE_HOME", p.dir.join("state-home"));
    command.env("HOME", p.dir.join("test-home"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn finished_event_and_hook_fire_once_with_report_and_env() {
    let p = Project::new("events-finish");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    spawn_one(&p, "alpha");

    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "alpha",
        "--summary",
        "all good",
    ]);
    assert!(ok, "{err}");

    let hook = wait_for_hook(&hook_log);
    let line = hook.lines().next().unwrap_or_default();
    assert!(line.starts_with("alpha|done|"), "{hook}");
    assert!(line.ends_with("|all good"), "{hook}");

    let lines = event_lines(&p);
    assert!(!lines.is_empty(), "no events were written");
    for line in &lines {
        assert_json_wellformed("events.jsonl line", line);
    }
    let finished: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("\"event\":\"worker.finished\""))
        .collect();
    assert_eq!(finished.len(), 1, "{lines:?}");
    let line = finished[0];
    assert!(line.contains("\"name\":\"alpha\""), "{line}");
    assert!(line.contains("\"status\":\"done\""), "{line}");
    assert!(line.contains("\"exit_code\":0"), "{line}");
    assert!(line.contains("\"report\":\"all good\""), "{line}");
    assert!(line.contains("\"ts\":"), "{line}");

    // Refreshing the same terminal record again must not append a second
    // transition or invoke the hook again.
    let (ok, _, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let lines = event_lines(&p);
    let finished = lines
        .iter()
        .filter(|l| l.contains("\"event\":\"worker.finished\""))
        .count();
    assert_eq!(finished, 1, "{lines:?}");
    assert_eq!(
        fs::read_to_string(&hook_log).unwrap().lines().count(),
        1,
        "hook ran twice"
    );
}

#[test]
fn natural_exit_emits_finished_event_once_and_runs_hook() {
    let p = Project::new("events-natural-exit");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    spawn_one(&p, "beta");

    let env = [("MX_FAKE_PANE_DEAD", "1")];
    let (ok, _, err) = p.run_env(&["worker", "list", "--json"], &env);
    assert!(ok, "{err}");

    let hook = wait_for_hook(&hook_log);
    assert!(hook.starts_with("beta|exited|"), "{hook}");

    let lines = event_lines(&p);
    let finished: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("\"event\":\"worker.finished\""))
        .collect();
    assert_eq!(finished.len(), 1, "{lines:?}");
    assert!(finished[0].contains("\"status\":\"exited\""), "{lines:?}");

    // A second refresh re-synthesizes `exited` in memory; the event log
    // deduplication must keep it one event and one hook run.
    let (ok, _, err) = p.run_env(&["worker", "list", "--json"], &env);
    assert!(ok, "{err}");
    let finished = event_lines(&p)
        .iter()
        .filter(|l| l.contains("\"event\":\"worker.finished\""))
        .count();
    assert_eq!(finished, 1);
    assert_eq!(
        fs::read_to_string(&hook_log).unwrap().lines().count(),
        1,
        "hook ran twice on repeated synthetic exits"
    );
}

#[test]
fn watch_since_replays_events_and_any_returns_on_finish() {
    let p = Project::new("events-watch-since");
    write_config(&p.dir);
    spawn_one(&p, "gamma");
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "gamma",
        "--summary",
        "ready",
    ]);
    assert!(ok, "{err}");

    let started = Instant::now();
    let (ok, out, err) = p.run(&[
        "worker",
        "watch",
        "--all",
        "--json",
        "--since",
        "0",
        "--any",
    ]);
    assert!(ok, "watch failed: {err}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "watch --any did not return promptly"
    );
    let lines: Vec<&str> = out.lines().collect();
    assert!(!lines.is_empty(), "watch printed nothing");
    for line in &lines {
        assert_json_wellformed("watch NDJSON", line);
    }
    let finished = lines
        .iter()
        .find(|l| l.contains("\"event\":\"worker.finished\""))
        .unwrap_or_else(|| panic!("no finished event in {out}"));
    assert!(finished.contains("\"name\":\"gamma\""), "{finished}");
    assert!(finished.contains("\"status\":\"done\""), "{finished}");
    assert!(finished.contains("\"report\":\"ready\""), "{finished}");
}

#[test]
fn watch_streams_a_finish_that_happens_while_it_runs() {
    let p = Project::new("events-watch-live");
    write_config(&p.dir);
    spawn_one(&p, "delta");
    let mut child = spawn_watch_child(&p, &["worker", "watch", "--all", "--json", "--any"]);
    // Let the watcher start and establish its starting cursor at the current
    // end of the log before the finish happens.
    std::thread::sleep(Duration::from_millis(900));
    assert!(
        child.try_wait().unwrap().is_none(),
        "watch exited before any worker finished"
    );
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "delta",
        "--summary",
        "live finish",
    ]);
    assert!(ok, "{err}");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("watch --any did not return after a live finish");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    let err = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(output.status.success(), "watch failed: {out} {err}");
    let finished = out
        .lines()
        .find(|l| l.contains("\"event\":\"worker.finished\""))
        .unwrap_or_else(|| panic!("no live finish in {out} {err}"));
    assert_json_wellformed("watch live NDJSON", finished);
    assert!(finished.contains("\"name\":\"delta\""), "{finished}");
    assert!(finished.contains("\"report\":\"live finish\""), "{finished}");
}
