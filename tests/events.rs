//! Worker lifecycle events, `mx worker watch`, and the `on_worker_finish` hook.

mod common;

use common::*;
use std::fmt::Write as _;
use std::fs;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn add_finish_hook(p: &Project) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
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
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    let _ = writeln!(
        text,
        "\n[notifications]\non_worker_finish = {}",
        toml_escape_lit(&script.display().to_string())
    );
    fs::write(&config, text).unwrap();
    log
}

fn event_lines(p: &Project) -> Vec<String> {
    fs::read_to_string(state_dir(&p.dir).join("events.jsonl"))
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
    command.env("MX_STATE_HOME", p.dir.join("state-home"));
    command.env("HOME", p.dir.join("test-home"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// The lines a child prints, as they come.
fn lines_of(child: &mut Child) -> std::sync::mpsc::Receiver<String> {
    use std::io::BufRead as _;
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// The hook log once it has `count` lines, and shortly after, so that a run too
/// many shows.
fn hook_runs(log: &std::path::Path, count: usize) -> Vec<String> {
    let read = || -> Vec<String> {
        fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while read().len() < count && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(150));
    read()
}

fn run_ok(p: &Project, args: &[&str]) -> String {
    let (ok, out, err) = p.run(args);
    assert!(ok, "{args:?}: {err}");
    out
}

#[test]
fn finished_event_and_hook_fire_once_with_report_and_env() {
    let p = Project::new("events-finish");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    spawn_one(&p, "alpha");

    let (ok, _, err) = p.run(&["worker", "submit-result", "alpha", "--summary", "all good"]);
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
fn watch_since_replays_events_from_an_earlier_cursor() {
    let p = Project::new("events-watch-since");
    write_config(&p.dir);
    spawn_one(&p, "gamma");
    let (ok, _, err) = p.run(&["worker", "submit-result", "gamma", "--summary", "ready"]);
    assert!(ok, "{err}");

    let mut child = spawn_watch_child(&p, &["worker", "watch", "--all", "--json", "--since", "0"]);
    let rx = lines_of(&mut child);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut lines: Vec<String> = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Ok(line) = rx.recv_timeout(left) {
            let done = line.contains("\"event\":\"worker.finished\"");
            lines.push(line);
            if done {
                break;
            }
        } else {
            let _ = child.kill();
            let _ = child.wait();
            panic!("watch did not replay a finished event in time");
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(!lines.is_empty(), "watch printed nothing");
    for line in &lines {
        assert_json_wellformed("watch NDJSON", line);
    }
    let finished = lines
        .iter()
        .find(|l| l.contains("\"event\":\"worker.finished\""))
        .unwrap_or_else(|| panic!("no finished event in {lines:?}"));
    assert!(finished.contains("\"name\":\"gamma\""), "{finished}");
    assert!(finished.contains("\"status\":\"done\""), "{finished}");
    assert!(finished.contains("\"report\":\"ready\""), "{finished}");
}

/// P0-08: a message reopens a worker that failed, so its second report counts:
/// status, event and hook.
#[test]
fn a_worker_reopened_by_a_message_finishes_a_second_time() {
    let p = Project::new("events-second-turn");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    spawn_one(&p, "kid");
    let (ok, _, _) = p.run(&[
        "worker",
        "submit-result",
        "kid",
        "--fail",
        "--summary",
        "one",
    ]);
    assert!(!ok, "a recorded failure exits 1");
    run_ok(&p, &["worker", "send", "kid", "fix it and try again"]);
    let (ok, _, _) = p.run(&["worker", "wait", "kid", "--timeout", "1"]);
    assert!(!ok, "wait must wait for the second turn");
    run_ok(&p, &["worker", "submit-result", "kid", "--summary", "two"]);
    run_ok(&p, &["worker", "wait", "kid", "--timeout", "1"]);

    let runs = hook_runs(&hook_log, 2);
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(runs
        .iter()
        .any(|r| r.starts_with("kid|error|") && r.ends_with("|one")));
    assert!(runs
        .iter()
        .any(|r| r.starts_with("kid|done|") && r.ends_with("|two")));
}

/// P1-21: a worker spawned under a name that reported before does not inherit
/// that report when it dies without one.
#[test]
fn a_successor_does_not_report_the_result_of_its_predecessor() {
    let p = Project::new("events-successor");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    spawn_one(&p, "api");
    run_ok(
        &p,
        &["worker", "submit-result", "api", "--summary", "all good"],
    );
    run_ok(&p, &["worker", "kill", "api", "--forget"]);
    spawn_one(&p, "api");
    let (ok, _, err) = p.run_env(&["worker", "list"], &[("MX_FAKE_PANE_DEAD", "1")]);
    assert!(ok, "{err}");
    let runs = hook_runs(&hook_log, 2);
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(
        runs[1].starts_with("api|exited|") && runs[1].ends_with('|'),
        "{runs:?}"
    );
    // The history stays readable, marked as what it is.
    let (ok, out, err) = p.run(&["worker", "inbox", "api", "--reset"]);
    assert!(ok, "{err}");
    assert!(out.contains("all good"), "{out}");
    assert!(err.contains("line 1 of the outbox"), "{err}");
}

/// TEST-13: whatever ends a worker, and whatever happens to it afterwards, the
/// hook runs once.
#[test]
fn the_hook_runs_once_for_every_way_to_end() {
    let p = Project::new("events-hook-once");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    for name in ["reported", "failed", "parked", "closed"] {
        spawn_one(&p, name);
    }
    run_ok(
        &p,
        &["worker", "submit-result", "reported", "--summary", "r"],
    );
    run_ok(&p, &["worker", "status", "failed", "error"]);
    run_ok(&p, &["worker", "status", "parked", "paused"]);
    run_ok(&p, &["worker", "kill", "closed"]);
    spawn_one(&p, "crashed");
    let dead = [("MX_FAKE_PANE_DEAD", "1")];
    for _ in 0..2 {
        let (ok, _, err) = p.run_env(&["worker", "list"], &dead);
        assert!(ok, "{err}");
    }
    for name in ["reported", "failed", "parked", "closed", "crashed"] {
        run_ok(&p, &["worker", "kill", name]);
        run_ok(&p, &["worker", "kill", name, "--forget"]);
    }
    let mut runs: Vec<String> = hook_runs(&hook_log, 5)
        .iter()
        .map(|run| run.split('|').take(2).collect::<Vec<_>>().join(" "))
        .collect();
    runs.sort();
    assert_eq!(
        runs,
        [
            "closed killed",
            "crashed exited",
            "failed error",
            "parked paused",
            "reported done"
        ]
    );
}

/// P1-23: a report too long for an environment variable is cut when it is
/// written, and still reaches the inbox, the event and the hook.
#[test]
fn a_very_long_report_is_cut_and_still_delivered() {
    let p = Project::new("events-long-report");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    spawn_one(&p, "novel");
    let text = "word ".repeat(1 << 20);
    let (ok, _, err) = p.run_stdin(&["worker", "submit-result", "novel", "--stdin"], &text, &[]);
    assert!(ok, "{err}");
    assert!(err.contains("--artifact"), "{err}");
    let runs = hook_runs(&hook_log, 1);
    assert_eq!(runs.len(), 1, "the hook did not run");
    assert!(
        runs[0].contains("[truncated by mx: "),
        "no note in the report"
    );
    let out = run_ok(&p, &["worker", "inbox", "novel"]);
    assert!(out.len() < 70_000 && out.contains("[truncated by mx: "));
}

/// P1-24: a `done` that waits in the status channel is not outranked by a
/// message, and a broadcast leaves it at that.
#[test]
fn a_queued_report_survives_a_message() {
    let p = Project::new("events-queued-send");
    write_config(&p.dir);
    spawn_one(&p, "kid");
    // Without the registry lock the report can only be queued.
    let lock = state_dir(&p.dir).join("workers.lock");
    let _ = fs::remove_file(&lock);
    fs::create_dir(&lock).unwrap();
    let out = run_ok(
        &p,
        &["worker", "submit-result", "kid", "--summary", "ready"],
    );
    assert!(out.contains("queued"), "{out}");
    fs::remove_dir(&lock).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    run_ok(&p, &["worker", "send", "kid", "and now this"]);
    let statuses: Vec<String> = event_lines(&p)
        .iter()
        .map(|line| {
            let rest = line.split("\"status\":\"").nth(1).unwrap();
            rest.split('"').next().unwrap().to_string()
        })
        .collect();
    assert_eq!(statuses, ["running", "done", "running"]);
}

/// P2-22 and TEST-14: a name nobody has is an error, and a watch prints only
/// the names asked for, from where it was told to, and no half line.
#[test]
fn watch_filters_resumes_and_waits_for_whole_lines() {
    use std::io::Write as _;
    let p = Project::new("events-watch-names");
    write_config(&p.dir);
    spawn_one(&p, "one");
    spawn_one(&p, "two");
    let (ok, _, err) = p.run(&["worker", "watch", "one", "nobody"]);
    assert!(!ok);
    assert!(err.contains("unknown worker `nobody`"), "{err}");

    run_ok(
        &p,
        &["worker", "submit-result", "one", "--summary", "first"],
    );
    run_ok(
        &p,
        &["worker", "submit-result", "two", "--summary", "second"],
    );
    // Events 1 and 2 are the spawns: resume after them, for `two` only.
    let mut child = spawn_watch_child(&p, &["worker", "watch", "two", "--json", "--since", "2"]);
    let rx = lines_of(&mut child);
    let next = |ms| rx.recv_timeout(Duration::from_millis(ms));
    let replayed = next(5000).unwrap();
    // The same event once more, written in two halves.
    let again = replayed.replacen("\"seq\":4", "\"seq\":5", 1) + "\n";
    let (start, rest) = again.split_at(again.len() / 2);
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(state_dir(&p.dir).join("events.jsonl"))
        .unwrap();
    log.write_all(start.as_bytes()).unwrap();
    let half = next(900);
    log.write_all(rest.as_bytes()).unwrap();
    let whole = next(5000);
    let more = next(700);
    let _ = child.kill();
    let _ = child.wait();
    assert!(replayed.contains("\"report\":\"second\""));
    assert!(half.is_err(), "half a line was printed: {half:?}");
    assert!(whole.unwrap().contains("\"seq\":5"));
    assert!(more.is_err(), "an event was printed twice: {more:?}");
}

/// What puts a finished worker back as it was, a restart or a message that
/// failed, is not a second end. The next real one is.
#[test]
fn a_rollback_does_not_finish_a_worker_again() {
    let p = Project::new("events-rollback");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    spawn_one(&p, "w");
    run_ok(&p, &["worker", "submit-result", "w", "--summary", "one"]);
    let finished = || {
        let lines = event_lines(&p);
        lines
            .iter()
            .filter(|l| l.contains("worker.finished"))
            .count()
    };
    let broken = [
        ("MX_FAKE_SEND_KEYS_FAIL", "1"),
        ("MX_FAKE_PASTE_BUFFER_FAIL", "1"),
    ];
    let (ok, _, err) = p.run_env(&["worker", "send", "w", "more"], &broken);
    assert!(!ok, "{err}");
    run_ok(&p, &["worker", "list"]);
    let (ok, _, err) = p.run_env(
        &["worker", "restart", "w"],
        &[("MX_FAKE_RESPAWN_PANE_FAIL", "1")],
    );
    assert!(!ok, "{err}");
    let out = run_ok(&p, &["worker", "list", "--json"]);
    assert!(out.contains("\"status\":\"done\""), "{out}");
    assert_eq!(finished(), 1, "{:?}", event_lines(&p));
    assert_eq!(hook_runs(&hook_log, 1).len(), 1);

    run_ok(&p, &["worker", "restart", "w"]);
    run_ok(&p, &["worker", "submit-result", "w", "--summary", "two"]);
    assert_eq!(finished(), 2, "{:?}", event_lines(&p));
    let runs = hook_runs(&hook_log, 2);
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(runs.iter().any(|run| run.ends_with("|two")), "{runs:?}");
}

/// Two observers that see different tmux servers take turns at `exited` and
/// `running`. The hook runs for the first `exited`, then for a report, or again
/// once a message put the worker back to work.
#[test]
fn a_worker_that_only_one_observer_sees_is_reported_once() {
    let p = Project::new("events-observers");
    write_config(&p.dir);
    let hook_log = add_finish_hook(&p);
    spawn_one(&p, "w");
    let look = |dead: &str| {
        let (ok, _, err) = p.run_env(&["worker", "list"], &[("MX_FAKE_PANE_DEAD", dead)]);
        assert!(ok, "{err}");
    };
    for dead in ["1", "0", "1", "0"] {
        look(dead);
    }
    assert_eq!(hook_runs(&hook_log, 1).len(), 1, "{:?}", event_lines(&p));
    run_ok(&p, &["worker", "send", "w", "go on"]);
    look("1");
    look("0");
    assert_eq!(hook_runs(&hook_log, 2).len(), 2, "{:?}", event_lines(&p));
    run_ok(&p, &["worker", "submit-result", "w", "--summary", "end"]);
    let runs = hook_runs(&hook_log, 3);
    assert_eq!(runs.len(), 3, "{runs:?}");
    assert!(runs.iter().any(|run| run.ends_with("|end")), "{runs:?}");
}
