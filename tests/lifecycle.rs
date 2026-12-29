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
    p.set_fake_sessions("work\n");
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
    assert!(
        log.lines()
            .any(|l| l.starts_with("send-keys -t %") && l.ends_with("-l -- ping")),
        "the text must be typed by pane_id, not by session name: {log}"
    );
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
/// The message path re-presses Enter once and logs the recovery, and when
/// the text is still parked after that re-press the send is refused, so a
/// parked message is never silently counted as delivered.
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
    // The fake never submits, so the payload is still there after
    // the recovery Enter too. That is T4's honest ack (comm04/comm10):
    // `confirm_submitted`'s result propagates through `send_as`, the
    // CLI exits non-zero instead of affirming a parked message.
    let before = keystrokes(&p.dir);
    let (ok, _, err) = p.run_env(
        &["worker", "send", "lead", "ping"],
        &[("MX_FAKE_COMPOSER", "> ")],
    );
    assert!(
        !ok,
        "a message still parked after the recovery Enter must not exit 0"
    );
    assert!(err.contains("parked"), "{err}");
    assert_eq!(
        keystrokes(&p.dir) - before,
        3,
        "text, first Enter, recovery Enter"
    );
    let trail = fs::read_to_string(state_dir(&p.dir).join("mx.log")).unwrap_or_default();
    assert!(trail.contains("still parked"), "{trail}");
    // No message-log line claims the parked text was delivered.
    let (ok, out, err) = p.run(&["worker", "messages", "lead", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");

    // An empty composer ignores the recovery Enter, so the ordinary path stays
    // at two keystrokes and no warning.
    let before = keystrokes(&p.dir);
    let (ok, _, err) = p.run(&["worker", "send", "lead", "pong"]);
    assert!(ok, "{err}");
    assert_eq!(keystrokes(&p.dir) - before, 2);
}

/// T5 (comm09-races P1-1, comm04): a restart/respawn between locating
/// the pane and typing into it must not deliver the text to the new
/// incarnation under a report of success. The pane is located by
/// `pane_id`, re-verified before typing, and typed by that id: a
/// respawn in between changes the incarnation, so the send refuses
/// before any keystroke and writes no message-log line.
///
/// Red on the base by code reading: `send_as` located only liveness
/// (`session_live`), typed through `=mx-lead:` (the session's active
/// pane, whoever owns it now) and returned `Ok` on its snapshot.
///
/// The fake has no hook that respawns on a `list-panes` call, so this
/// test wraps it: the wrapper delegates to the real fake and, after
/// every targeted `pane_id` locate of `mx-lead` and before any
/// keystroke, replays the intercepted socket globals (`-L ...`) into
/// a `respawn-pane` against the same fake server, returning the
/// stale locate output it captured before respawning. Replaying the
/// `-L` prefix matters: the fake keeps per-socket session state, so
/// a bare `respawn-pane` lands on the default server, finds no
/// `mx-lead` there and never churns the incarnation `send_as` reads
/// (the send then legitimately types into the still-current pane).
/// Respawning after every pre-typing locate, not just the first,
/// keeps the trigger independent of how many locates precede the
/// operative one: the re-verify before typing always compares the
/// operative locate against a successor incarnation.
#[test]
fn a_respawn_between_pane_locate_and_typing_is_refused_without_typing() {
    let p = Project::new("send-pane-respawn");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");

    let real = p.dir.join("tmux.real");
    let original = fs::read_to_string(p.dir.join("tmux")).unwrap();
    fs::write(&real, &original).unwrap();
    let mut perms = fs::metadata(&real).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&real, perms).unwrap();
    let typed = p.dir.join("pane-typed");
    let wrapper = format!(
        r#"#!/usr/bin/env python3
import subprocess, sys
REAL = {real:?}
TYPED = {typed:?}
args = sys.argv[1:]
def target_of(argv):
    for i, a in enumerate(argv):
        if a == "-t" and i + 1 < len(argv):
            return argv[i + 1]
    return ""
def session_of(target):
    t = target[1:] if target.startswith("=") else target
    return t.split(":")[0]
is_locate = "list-panes" in args and any("pane_id" in a for a in args) and session_of(target_of(args)) == "mx-lead"
is_typing = "send-keys" in args or "paste-buffer" in args or "load-buffer" in args
done = subprocess.run([REAL] + args, capture_output=True)
if is_typing:
    open(TYPED, "w").write("1")
elif is_locate:
    try:
        already_typed = open(TYPED).read().strip() == "1"
    except Exception:
        already_typed = False
    if not already_typed:
        prefix = args[:args.index("list-panes")]
        subprocess.run([REAL] + prefix + ["respawn-pane", "-k", "-t", "=mx-lead:", "-c", ".", "true"], capture_output=True)
sys.stdout.buffer.write(done.stdout)
sys.stderr.buffer.write(done.stderr)
sys.exit(done.returncode)
"#,
        real = real.display().to_string(),
        typed = typed.display().to_string(),
    );
    let tmux_path = p.dir.join("tmux");
    fs::write(&tmux_path, wrapper).unwrap();
    let mut perms = fs::metadata(&tmux_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&tmux_path, perms).unwrap();

    let (ok, _, err) = p.run(&["worker", "send", "lead", "ping-after-respawn"]);
    assert!(
        !ok,
        "a respawn between pane locate and typing must not report delivery"
    );
    assert!(
        err.contains("incarnation") && err.contains("changed"),
        "{err}"
    );
    let log = p.logged();
    assert!(log.contains("respawn-pane"), "{log}");
    assert!(
        !log.lines()
            .any(|l| l.starts_with("send-keys") && l.contains("ping-after-respawn")),
        "the text was typed after the pane incarnation changed: {log}"
    );
    let (ok, out, err) = p.run(&["worker", "messages", "lead", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}

/// T5 (comm09-races P1-1, comm04): two senders to the same pane are
/// serialised by the per-pane flock held across type+Enter, so their
/// texts cannot merge into one composer line submitted by the first
/// Enter. Both sends succeed, one whole text+Enter at a time.
///
/// Red on the base by code reading: the registry lock covered only
/// the locate, `send_text` (type, 100 ms gap, Enter) ran outside any
/// lock, so two concurrent senders stamp `text, text, Enter, Enter`.
#[test]
fn two_senders_to_the_same_pane_are_serialised_not_merged() {
    let p = Project::new("send-pane-serialised");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");

    std::thread::scope(|scope| {
        let first = scope.spawn(|| p.run(&["worker", "send", "lead", "first-sender-text"]));
        let second = scope.spawn(|| p.run(&["worker", "send", "lead", "second-sender-text"]));
        let (ok_first, _, err_first) = first.join().unwrap();
        let (ok_second, _, err_second) = second.join().unwrap();
        assert!(ok_first, "{err_first}");
        assert!(ok_second, "{err_second}");
    });

    let stamps = fs::read_to_string(p.dir.join("stamps.log")).unwrap_or_default();
    let sequence: Vec<&str> = stamps
        .lines()
        .filter(|l| {
            l.contains("first-sender-text")
                || l.contains("second-sender-text")
                || (l.contains("send-keys") && l.ends_with("Enter"))
        })
        .map(|l| {
            if l.contains("first-sender-text") {
                "text-1"
            } else if l.contains("second-sender-text") {
                "text-2"
            } else {
                "enter"
            }
        })
        .collect();
    assert!(
        sequence == ["text-1", "enter", "text-2", "enter"]
            || sequence == ["text-2", "enter", "text-1", "enter"],
        "the two sends merged into one composer line: {sequence:?}\n{stamps}"
    );

    let (ok, out, err) = p.run(&["worker", "messages", "lead", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("first-sender-text"), "{out}");
    assert!(out.contains("second-sender-text"), "{out}");
}

/// T5 (comm09-races P1-1, comm10 P3-4): when the locks cannot be
/// taken, the send fails honestly before typing instead of falling
/// back to a lock-free send that returns `Ok` on a snapshot. No
/// keystroke reaches the pane and no message-log line claims a
/// delivery that was never locked.
///
/// Red on the base by code reading: `send_as` caught the registry
/// lock error, set `lock_free`, typed anyway and returned `Ok`.
#[test]
fn a_send_whose_locks_cannot_be_taken_fails_before_typing() {
    let p = Project::new("send-pane-lock-down");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");

    // Same shape as the e2e read-only segment: drop the lock file,
    // then make the state dirs read-only so neither the registry
    // lock nor the per-pane send lock can be created.
    let state = state_dir(&p.dir);
    let workers = state.join("workers");
    let _ = fs::remove_file(state.join("workers.lock"));
    fs::set_permissions(&state, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&workers, fs::Permissions::from_mode(0o555)).unwrap();
    let (ok, _, err) = p.run(&["worker", "send", "lead", "ping-locked-out"]);
    fs::set_permissions(&workers, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(!ok, "a send that cannot take its locks must not exit 0");
    assert!(err.contains("lock"), "{err}");
    assert!(err.contains("not sent"), "{err}");
    let log = p.logged();
    assert!(
        !log.lines()
            .any(|l| l.starts_with("send-keys") && l.contains("ping-locked-out")),
        "the text was typed although no lock could be taken: {log}"
    );
    let (ok, out, err) = p.run(&["worker", "messages", "lead", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}

/// T4 (comm08): the spawn Keys payload is typed into the pane exactly
/// like a message, so it gets the same stripping. free-pi folds a
/// multiline task to one line, which kept ESC/`^C` verbatim on the
/// base; the typed line must carry only the visible text.
///
/// Red on the base by code reading: `deliver_task_by_keys` passed
/// `collapse_to_one_line(text)` straight to `type_text`.
#[test]
fn a_keys_spawn_task_is_stripped_before_typing() {
    let p = Project::new("spawn-keys-sanitize");
    let home = p.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let task = "go\x1b[31mred\x03now\nsecond\x1b[201~line";
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "alpha",
            "--harness",
            "freepi",
            "--task",
            task,
        ],
        &[("HOME", &home_s)],
    );
    assert!(ok, "{err}");
    let sent = sent_texts(&p);
    assert!(sent.contains("gorednow secondline"), "{sent:?}");
    assert!(!sent.contains('\x1b'), "raw ESC reached the pane: {sent:?}");
    assert!(!sent.contains('\x03'), "raw ^C reached the pane: {sent:?}");
    assert!(!sent.contains("[31m"), "{sent:?}");
    assert!(!sent.contains("[201~"), "{sent:?}");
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

/// A harness whose executable is not on PATH is refused before any tmux
/// session or worker record exists, so mx never opens an empty pane for a
/// harness the machine does not have.
#[test]
fn spawn_refuses_a_harness_that_is_not_installed() {
    let p = Project::new("harness-preflight");
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        r#"
[general]
default_harness = "claude"
session_prefix = "mx-"
status_hint = false

[harnesses.claude]
command = "echo"
prompt = "{task}"

[harnesses.ghost]
command = "definitely-not-installed-mx"
prompt = "{task}"
"#,
    )
    .unwrap();
    let (ok, _out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "ghost",
        "--harness",
        "ghost",
        "--task",
        "x",
    ]);
    assert!(!ok, "spawn of a missing harness must fail");
    assert!(err.contains("harness `ghost` is not installed"), "{err}");
    assert!(err.contains("definitely-not-installed-mx"), "{err}");
    assert!(err.contains("installed: claude"), "{err}");
    let log = p.logged();
    assert!(
        !log.contains("new-session"),
        "no session may be created: {log}"
    );
    assert!(
        !state_dir(&p.dir).join("workers/ghost.json").exists(),
        "a missing harness must leave no worker record"
    );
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

/// P3 incarnation: read one string field out of a pretty on-disk record
/// without depending on any internal API, so these tests also run (and
/// fail for the missing behaviour) on a build without the token.
fn record_file_text(p: &Project, name: &str) -> String {
    let dir = state_dir(&p.dir).join("workers");
    let mut paths: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("workers dir unreadable: {e}"))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    for path in paths {
        let text = fs::read_to_string(&path).unwrap_or_default();
        if text.contains(&format!("\"name\": \"{name}\""))
            || text.contains(&format!("\"name\":\"{name}\""))
        {
            return text;
        }
    }
    panic!("record {name} not found in {}", dir.display())
}

fn record_text_field(p: &Project, name: &str, field: &str) -> String {
    let text = record_file_text(p, name);
    let needle = format!("\"{field}\"");
    let at = text
        .find(&needle)
        .unwrap_or_else(|| panic!("record {name} has no `{field}` field: {text}"));
    let rest = text[at + needle.len()..].trim_start();
    let rest = rest
        .strip_prefix(':')
        .unwrap_or_else(|| panic!("record {name} `{field}` has no colon: {text}"))
        .trim_start();
    let rest = rest
        .strip_prefix('"')
        .unwrap_or_else(|| panic!("record {name} `{field}` is not a string: {text}"));
    rest.split('"').next().unwrap_or_default().to_string()
}

fn record_number_field(p: &Project, name: &str, field: &str) -> u64 {
    let text = record_file_text(p, name);
    let needle = format!("\"{field}\"");
    let at = text.find(&needle).expect("numeric field present");
    let rest = text[at + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':').expect("colon").trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().expect("numeric field parses")
}

/// P3-A (a): a successor spawned under the same name as a forgotten
/// predecessor — in practice the same second, with the same
/// deterministic session — must be a distinct incarnation: its record
/// carries a different incarnation token.
#[test]
fn spawn_successor_same_name_gets_a_distinct_incarnation() {
    let p = Project::new("incarnation-successor");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "phoenix", "--task", "first"]);
    assert!(ok, "{err}");
    let first = record_text_field(&p, "phoenix", "incarnation");
    assert!(
        !first.is_empty(),
        "a fresh spawn must carry an incarnation token"
    );
    let (ok, _, err) = p.run(&["worker", "kill", "phoenix", "--forget"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "phoenix", "--task", "second"]);
    assert!(ok, "{err}");
    let second = record_text_field(&p, "phoenix", "incarnation");
    assert_ne!(
        first, second,
        "same-name successor must not share the predecessor's incarnation"
    );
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

#[test]
fn list_json_exposes_the_parent_tree_shape() {
    let p = Project::new("json-parent");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let out = Command::new(mx())
        .args(["worker", "spawn", "--name", "child", "--task", "y"])
        .current_dir(&p.dir)
        .env_remove("MX_PARENT")
        .env_remove("MX_TMUX_SOCKET")
        .env(
            "PATH",
            format!("{}:{}", p.dir.display(), std::env::var("PATH").unwrap()),
        )
        .env("MX_AGENT", "lead")
        .env("MX_PROJECT", &p.dir)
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
        .env_remove("MX_PARENT")
        .env_remove("MX_TMUX_SOCKET")
        .env("MX_AGENT", "envagent")
        .env("MX_PROJECT", &p.dir)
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
    let parent_env = [("MX_AGENT", "lead")];
    for name in ["child", "grand"] {
        let mut cmd = Command::new(mx());
        cmd.args(["worker", "spawn", "--name", name, "--task", "x"])
            .current_dir(&p.dir)
            .env_remove("MX_TMUX_SOCKET")
            .env(
                "PATH",
                format!("{}:{}", p.dir.display(), std::env::var("PATH").unwrap()),
            )
            .env("MX_PROJECT", &p.dir)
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
    p.set_fake_sessions("");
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

/// `mx worker prune` bulk-removes finished workers. The 17-done-session wave
/// was a `kill --forget` loop, one process per worker; prune does the same
/// kill+forget in one pass, scoped to done by default and to error with
/// --failed, and --dry-run removes nothing. A real removal needs --yes
/// (see `prune_without_yes_refuses_and_removes_nothing`).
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
    let (ok, _, err) = p.run(&["worker", "prune", "--yes"]);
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
    assert!(!state_dir(&p.dir).join("workers/d1.json").exists());

    // --failed clears the error workers and leaves the running one.
    let (ok, _, err) = p.run(&["worker", "prune", "--failed", "--yes"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"e1\""), "{json}");
    assert!(!json.contains("\"name\":\"e2\""), "{json}");
    assert!(
        json.contains("\"name\":\"r1\""),
        "prune --failed took the running worker: {json}"
    );
}

/// `--yes` gate: a bare prune (or a filtered prune without --yes) is
/// refused with an error and removes nothing; --dry-run only lists (with
/// or without --yes); --yes alone performs the removal.
#[test]
fn prune_without_yes_refuses_and_removes_nothing() {
    let p = Project::new("prune-yes-gate");
    write_config(&p.dir);
    write_record(&p.dir, "d1.json", "d1", "mx-d1", "claude", "done", "x", "");
    write_record(&p.dir, "e1.json", "e1", "mx-e1", "claude", "error", "x", "");

    // Bare prune refuses explicitly and removes nothing.
    let (ok, out, err) = p.run(&["worker", "prune"]);
    assert!(!ok, "bare prune must refuse without --yes: {out} {err}");
    assert!(err.contains("--yes"), "refusal must name --yes: {err}");
    assert!(
        err.contains("--dry-run"),
        "refusal must name --dry-run: {err}"
    );
    // A filtered prune without --yes refuses the same way.
    let (ok, _, err) = p.run(&["worker", "prune", "--failed"]);
    assert!(!ok, "prune --failed without --yes must refuse: {err}");
    assert!(err.contains("--yes"), "refusal must name --yes: {err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["d1", "e1"] {
        assert!(
            json.contains(&format!("\"name\":\"{name}\"")),
            "refused prune removed {name}: {json}"
        );
    }
    assert!(state_dir(&p.dir).join("workers/d1.json").exists());

    // --dry-run alone lists and removes nothing, and --yes does not turn
    // a dry run into a removal.
    for args in [
        vec!["worker", "prune", "--dry-run"],
        vec!["worker", "prune", "--dry-run", "--yes"],
    ] {
        let (ok, out, err) = p.run(&args);
        assert!(ok, "{err}");
        assert!(out.contains("would prune 1 worker(s):"), "{out}");
        assert!(out.contains("d1"), "{out}");
        assert!(
            state_dir(&p.dir).join("workers/d1.json").exists(),
            "dry run removed d1"
        );
    }

    // --yes alone executes the default (done) prune.
    let (ok, out, err) = p.run(&["worker", "prune", "--yes"]);
    assert!(ok, "{err}");
    assert!(out.contains("d1 pruned"), "{out}");
    assert!(out.contains("pruned 1 worker(s)"), "{out}");
    assert!(!state_dir(&p.dir).join("workers/d1.json").exists());
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"d1\""), "{json}");
    assert!(
        json.contains("\"name\":\"e1\""),
        "default prune took e1: {json}"
    );
}

/// LC-06: a done parent with a still-running child -- the dry-run lists
/// only the workers the prune will really take (the done parent and the
/// done child, each selected in its own right) and names the living
/// descendant as skipped; the real run leaves that descendant alive and
/// counts only the records actually removed.
#[test]
fn prune_excludes_and_names_a_living_descendant_of_a_done_parent() {
    let p = Project::new("prune-tree");
    write_config(&p.dir);
    // A real parent with two children: one still running, one done. The
    // parent itself reports done, so the default prune scope selects the
    // done pair and must leave the running child (and its session) alone.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "parent", "--task", "x"]);
    assert!(ok, "{err}");
    for name in ["child", "donekid"] {
        let (ok, _, err) = p.run_env(
            &["worker", "spawn", "--name", name, "--task", "x"],
            &[("MX_AGENT", "parent")],
        );
        assert!(ok, "{err}");
    }
    for name in ["parent", "donekid"] {
        let (ok, _, err) = p.run(&["worker", "status", name, "done"]);
        assert!(ok, "{err}");
    }
    // Parent linkage by hand: a test runner under a real tty resolves the
    // spawner by pane (SPEC-02) and ignores `MX_AGENT`, so the env-spawned
    // children would be roots. The on-disk records are the fixture here.
    for name in ["child", "donekid"] {
        let record = fs::read_dir(state_dir(&p.dir).join("workers"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                fs::read_to_string(path)
                    .is_ok_and(|text| text.contains(&format!("\"name\": \"{name}\"")))
            })
            .expect("child record must exist");
        let text = fs::read_to_string(&record).unwrap();
        let text = text.replacen("\"parent\": \"\"", "\"parent\": \"parent\"", 1);
        assert!(text.contains("\"parent\": \"parent\""), "{text}");
        fs::write(&record, text).unwrap();
    }

    let (ok, out, err) = p.run(&["worker", "prune", "--dry-run"]);
    assert!(ok, "{err}");
    assert!(out.contains("would prune 2 worker(s):"), "{out}");
    // The would-prune list (before the skip heading) must not contain the
    // living child; the skip section names it with its status.
    let (affected, skipped) = out
        .split_once("would skip")
        .unwrap_or_else(|| panic!("dry-run must name skipped descendants: {out}"));
    assert!(affected.contains("parent"), "{out}");
    assert!(affected.contains("donekid"), "{out}");
    assert!(
        !affected.contains("child"),
        "dry-run listed the living child as affected: {out}"
    );
    assert!(skipped.contains("child (running)"), "{out}");
    // Nothing was removed by the preview.
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    for name in ["parent", "child", "donekid"] {
        assert!(
            json.contains(&format!("\"name\":\"{name}\"")),
            "dry-run removed {name}: {json}"
        );
    }

    let (ok, out, err) = p.run(&["worker", "prune", "--yes"]);
    assert!(ok, "{err}");
    assert!(out.contains("parent pruned"), "{out}");
    assert!(out.contains("donekid pruned"), "{out}");
    assert!(
        out.contains("skipped descendant child (running)"),
        "the living descendant was cascaded over silently: {out}"
    );
    // The counter is the real removal count: parent + donekid, no
    // double-count of the selected descendant, no credit for `child`.
    assert!(out.contains("pruned 2 worker(s)"), "{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"parent\""), "{json}");
    assert!(!json.contains("\"name\":\"donekid\""), "{json}");
    assert!(
        json.contains("\"name\":\"child\""),
        "prune took the living child: {json}"
    );
    // The living descendant's session was never closed.
    let sessions = p.fake_sessions();
    assert!(
        sessions.contains("mx-child"),
        "living descendant session closed: {sessions}"
    );
    assert!(!sessions.contains("mx-parent"), "{sessions}");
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
    // There is no tool allowlist left to gate `children`, so the same read
    // answers for a worker as for the orchestrator.
    let (ok, _, err) = p.run_env(&["worker", "children"], &[("MX_AGENT", "child")]);
    assert!(ok, "{err}");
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

/// A non-default `--socket` must reach the harness environment and stay the
/// lifecycle target afterwards: the env var is what keeps a worker's own `mx`
/// calls on the same server, and the record is what a later kill follows.
#[test]
fn a_spawn_pins_the_requested_socket_for_the_env_and_the_lifecycle() {
    let p = Project::new("socket-pin");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "--socket", "probe", "spawn", "--name", "pinned", "--task", "x",
    ]);
    assert!(ok, "{err}");
    let log = p.logged();
    assert!(
        log.contains("MX_TMUX_SOCKET probe"),
        "the harness env does not carry the resolved socket: {log}"
    );
    assert!(
        p.fake_sessions().contains("mx-pinned"),
        "the session was not created on the named server"
    );
    let before = p
        .socket_log()
        .lines()
        .filter(|line| *line == "probe")
        .count();
    let (ok, _, err) = p.run(&["worker", "kill", "pinned"]);
    assert!(ok, "{err}");
    let after = p
        .socket_log()
        .lines()
        .filter(|line| *line == "probe")
        .count();
    assert!(
        after > before,
        "the kill did not follow the socket recorded on the worker"
    );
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
        let path = format!(
            "{}:{}",
            dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(mx());
        command
            .args(["worker", "deny", "migrate"])
            .current_dir(&dir)
            .env("PATH", &path);
        scrub_worker_env(&mut command);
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
            let path = format!(
                "{}:{}",
                dir.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let mut command = Command::new(mx());
            command.args(args).current_dir(&dir).env("PATH", &path);
            scrub_worker_env(&mut command);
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
        elapsed < std::time::Duration::from_secs(20),
        "wait did not unblock at approve+done (timeout is 30 s): {elapsed:?}"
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
    let config = state_dir(&p.dir).join("config.toml");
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

    let config = state_dir(&p.dir).join("config.toml");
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
    let config = state_dir(&p.dir).join("config.toml");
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
    // CLI-05: the "(available: ...)" list names only enabled harnesses.
    let available = err.split("(available:").nth(1).unwrap_or("");
    assert!(
        !available.contains("claude"),
        "a disabled harness listed as available: {err}"
    );
}

/// A harness that prints a table is read by column: the header row is dropped
/// and only the model field is kept.
#[test]
fn models_reads_a_table_by_column() {
    let p = Project::new("models-table");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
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

/// A `models_command` that exits non-zero surfaces its stderr. The static list
/// answers in its place; without one the command fails.
#[test]
fn models_command_failure_surfaces_stderr_and_falls_back() {
    let p = Project::new("models-fail");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        "\n[harnesses.boom]\ncommand = \"echo\"\nprompt = \"\"\n\
         models = [\"fallback\"]\n\
         models_command = [\"sh\", \"-c\", \"echo kaboom >&2; exit 3\"]\n",
    );
    fs::write(&config, text).unwrap();
    let (ok, out, err) = p.run(&["models", "boom"]);
    assert!(ok, "the static list answers: {err}");
    assert_eq!(out, "fallback\n");
    assert!(err.contains("kaboom"), "stderr must be surfaced: {err}");

    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text.replace("models = [\"fallback\"]\n", "")).unwrap();
    let (ok, _, err) = p.run(&["models", "boom"]);
    assert!(!ok, "a failing models_command with no fallback must fail");
    assert!(err.contains("kaboom"), "stderr must be surfaced: {err}");
}

/// A `models_command` that prints nothing falls back to the static `models`
/// list rather than reporting an empty catalog.
#[test]
fn models_command_with_no_output_falls_back_to_static_list() {
    let p = Project::new("models-quiet");
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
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
    let config = state_dir(&p.dir).join("config.toml");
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
    let record = fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| fs::read_to_string(path).is_ok_and(|text| text.contains("\"chank\"")))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = state_dir(&p.dir)
        .join("status")
        .join(format!("{stem}.status"));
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
/// `paused` revive only through a direct send or a restart, `denied`/`killed`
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
        let on_disk = fs::read_to_string(
            state_dir(&p.dir)
                .join("workers")
                .join(format!("{name}.json")),
        )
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
/// another worker's subtree. The name is optional and the default is still
/// the caller.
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

/// Reading a status is not writing one: a worker may read any worker's status
/// and may write its own record's, and control is CLI-only.
#[test]
fn a_worker_reads_and_writes_a_status() {
    let p = Project::new("status-read-write");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "child", "--task", "y"]);
    assert!(ok, "{err}");
    let child = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];

    let (ok, out, err) = p.run_env(&["worker", "status", "lead"], &child);
    assert!(ok, "a read is not a write: {err}");
    assert!(out.contains("lead"), "{out}");

    let (ok, _, err) = p.run_env(&["worker", "status", "lead", "done"], &child);
    assert!(ok, "a worker may write a status from the CLI: {err}");
    let (_, out, _) = p.run(&["worker", "status", "lead"]);
    assert!(out.contains("lead done"), "{out}");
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
    let cfg = fs::read_to_string(state_dir(&p.dir).join("config.toml")).unwrap();
    let cfg = cfg.replacen("[general]\n", "[general]\nidle_timeout_secs = 1\n", 1);
    fs::write(state_dir(&p.dir).join("config.toml"), cfg).unwrap();
    let (ok, _, err) = p.run(&["spawn", "--name", "stuck", "--task", "x"]);
    assert!(ok, "{err}");

    // A worker whose pane just wrote is not idle, even with the check on. The
    // stamp is put slightly in the *future* rather than at "now": pinning it to
    // now still raced the 1 s threshold against the subprocess spawn under load
    // (observed once in a full-suite run), while a future stamp cannot age out
    // at all. mx reads "no activity since T" as a saturating subtraction, so a
    // clock a few seconds ahead is simply not idle.
    let fresh = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 30)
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
    let workers = state_dir(&p.dir).join("workers");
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

/// `lead` with a `mid` below it, a `leaf` below that, and `other` beside it.
fn family(p: &Project, status: &str) {
    write_config(&p.dir);
    for (name, parent) in [
        ("lead", ""),
        ("mid", "lead"),
        ("leaf", "mid"),
        ("other", ""),
    ] {
        let (file, session) = (format!("{name}.json"), format!("mx-{name}"));
        write_record(&p.dir, &file, name, &session, "omp", status, "x", parent);
    }
}

fn has_record(p: &Project, name: &str) -> bool {
    state_dir(&p.dir)
        .join(format!("workers/{name}.json"))
        .exists()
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

/// Prune run by a worker narrows to its descendants, all of them, and says so.
#[test]
fn prune_by_a_worker_is_narrowed_to_its_descendants() {
    let p = Project::new("prune-rights");
    family(&p, "done");
    let (ok, out, err) = p.run_env(&["worker", "prune", "--yes"], &[("MX_WORKER", "lead")]);
    assert!(ok, "{err}");
    assert!(out.contains("pruned 2 worker(s)"), "{out}");
    assert!(err.contains("only its own descendants"), "{err}");
    assert!(has_record(&p, "lead") && has_record(&p, "other"));
    let (ok, out, err) = p.run_env(&["worker", "prune", "--yes"], &[("MX_WORKER", "ghost")]);
    assert!(ok, "{err}");
    assert!(out.contains("no matching workers"), "{out}");
}

/// One worker that cannot be removed does not keep the others, and the command
/// still fails.
#[test]
fn prune_goes_on_after_a_failure() {
    let p = Project::new("prune-failure");
    family(&p, "done");
    // A file where the transcript directory goes cannot be removed as one.
    let transcripts = state_dir(&p.dir).join("omp/sessions");
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(transcripts.join("mx-leaf"), "").unwrap();
    let (ok, out, err) = p.run(&["worker", "prune", "--yes"]);
    assert!(!ok, "{out}");
    assert!(out.contains("failed leaf"), "{out}");
    assert!(out.contains("pruned 3 worker(s)"), "{out}");
    assert!(err.contains("1 worker(s) could not be pruned"), "{err}");
    assert!(has_record(&p, "leaf") && !has_record(&p, "other"));
}

/// Restarting the session one runs in ends the restart before it starts again.
#[test]
fn restart_refuses_the_callers_own_session() {
    let p = Project::new("restart-self");
    family(&p, "running");
    let before = p.logged();
    let (ok, _, err) = p.run_env(&["worker", "restart", "lead"], &[("MX_WORKER", "lead")]);
    assert!(!ok);
    assert!(err.contains("refusing to restart `lead`"), "{err}");
    assert_eq!(p.logged(), before, "{}", p.logged());
}

/// A moved project keeps its workers in reach: they are listed and closed by the
/// old path, `doctor` names it, and nothing starts there.
#[test]
fn a_project_whose_folder_is_gone_is_still_listed_and_closed() {
    let p = Project::new("moved");
    let old = p.dir.join("old");
    fs::create_dir(&old).unwrap();
    write_config(&p.dir);
    let config = state_dir(&p.dir).join("config.toml");
    let here = state_dir_in(&p.dir.join("state-home"), &old);
    fs::create_dir_all(&here).unwrap();
    fs::copy(config, here.join("config.toml")).unwrap();
    let old_arg = old.canonicalize().unwrap().display().to_string();
    let run = |args: &[&str]| p.run(&[&["--root", old_arg.as_str()], args].concat());
    let (ok, _, err) = run(&["worker", "spawn", "--name", "w", "--task", "x"]);
    assert!(ok, "{err}");
    fs::rename(&old, p.dir.join("new")).unwrap();

    let (_, out, err) = p.run(&["doctor"]);
    assert!(
        out.contains(&format!("{old_arg} no longer exists")),
        "{out}{err}"
    );
    let (ok, out, err) = run(&["worker", "list"]);
    assert!(ok, "{err}");
    assert!(out.contains('w'), "{out}");
    let (ok, _, err) = run(&["worker", "spawn", "--name", "v", "--task", "x"]);
    assert!(!ok);
    assert!(err.contains("cannot access"), "{err}");
    let (ok, _, err) = run(&["worker", "kill", "w", "--forget"]);
    assert!(ok, "{err}");
    let (_, out, _) = p.run(&["doctor"]);
    assert!(!out.contains("no longer exists"), "{out}");
    assert!(!old.exists(), "the old folder came back");
}

/// `maybe_retry_turn_failure` is the state machine that ends a provider-down
/// loop: a live worker whose pane keeps printing `turn failed` must, once its
/// retry budget is spent, be persisted as `status = "error"` and leave an
/// abandon line in `mx log`. A regression in the gate or the `registry::update`
/// save would leave the worker `running` forever — the exact bug this fixes.
///
/// `turn_retry_max = 0` disables the retry, so the first sighting is already
/// exhausted. `wait` drives the transition; `list` looks once and reads no busy
/// pane, so it changes nothing.
#[test]
fn a_turn_failure_loop_ends_in_error_status_and_a_log_line() {
    let p = Project::new("turn-retry");
    write_config(&p.dir);
    // Spend the whole retry budget on the first sighting.
    let cfg = fs::read_to_string(state_dir(&p.dir).join("config.toml")).unwrap();
    let cfg = cfg.replacen("[general]\n", "[general]\nturn_retry_max = 0\n", 1);
    fs::write(state_dir(&p.dir).join("config.toml"), cfg).unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "wedged", "--task", "x"]);
    assert!(ok, "{err}");

    // The pane keeps printing the provider-down signature the harness retries.
    let failed = [("MX_FAKE_PANE", "turn failed: 503 all providers failed")];
    let captures = p.logged().matches("capture-pane").count();
    let (ok, json, err) = p.run_env(&["worker", "list", "--json"], &failed);
    assert!(ok, "{err}");
    assert!(json.contains("\"status\":\"running\""), "{json}");
    assert_eq!(p.logged().matches("capture-pane").count(), captures);
    let (ok, out, err) = p.run_env(&["worker", "wait", "wedged", "--timeout", "4"], &failed);
    assert!(ok, "{err}");
    assert!(out.contains("finished: wedged."), "{out}");
    assert!(
        out.contains("errors: wedged (provider turn failed"),
        "{out}"
    );
    assert_eq!(tst02_disk_status(&p, "wedged"), "error");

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

/// END-TO-END lifecycle contract: one worker driven through
/// `spawn` → `list --json` → `send` → `status` → `kill` → `restore`, pinning
/// the tmux argv and the JSON record shape at each step.
///
/// It also pins two documented invariants inside the same flow: a
/// terminal (`done`) record is never recreated by `restore`, and a `send` from
/// a read-only caller — one that cannot take the registry lock — is refused
/// honestly before typing (T5: no lock-free send may return `Ok` on a
/// snapshot, and no maildrop line may claim the delivery).
#[test]
fn end_to_end_lifecycle_contract() {
    let p = Project::new("e2e-lifecycle");
    // `status_hint` on plus an `orchestrator_session` make the spawn emit both
    // the status-right hint and the prefix return-key binding, so the argv
    // contract covers all three post-session touches (hint, return-key, launch).
    fs::create_dir_all(state_dir(&p.dir)).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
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
        log.contains("bind-key -T prefix -- O run-shell")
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
        p.logged()
            .lines()
            .any(|l| l.starts_with("send-keys -t %") && l.contains("'status?'")),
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

    // --- T5: a read-only caller's send is refused honestly -------------------
    // `.mx` read-only to the caller: the registry lock (in `.mx`) cannot be
    // taken, so the send fails before typing instead of the old lock-free
    // fallback that typed anyway, returned `Ok` on a snapshot and queued its
    // log line beside the caller's own OUTBOX (`sandbox/sender/MESSAGES.jsonl`).
    // No keystroke reaches the pane and no maildrop line claims a delivery.
    let state = state_dir(&p.dir);
    let workers = state.join("workers");
    // The lock file already exists (an earlier spawn created it) and is itself
    // writable, so opening it would succeed whatever the directory mode says.
    // Remove it while `.mx` is still writable, then lock creation fails.
    let _ = fs::remove_file(state.join("workers.lock"));
    fs::set_permissions(&state, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&workers, fs::Permissions::from_mode(0o555)).unwrap();
    // The read-only send targets `live`: neither lock can be created under
    // the read-only state dir, so it must refuse before typing anything.
    let sender_env = [("MX_AGENT", "sender")];
    let (ok, _, err) = p.run_env(
        &["worker", "send", "live", "queued while read-only"],
        &sender_env,
    );
    fs::set_permissions(&workers, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !ok,
        "a read-only send must fail honestly instead of a lock-free Ok"
    );
    assert!(err.contains("lock"), "{err}");
    assert!(
        !p.logged()
            .lines()
            .any(|l| l.starts_with("send-keys") && l.contains("queued while read-only")),
        "the read-only send reached the pane without its locks: {}",
        p.logged()
    );
    let maildrop = p.dir.join("sandbox/sender/MESSAGES.jsonl");
    let queued = fs::read_to_string(&maildrop).unwrap_or_default();
    assert!(!queued.contains("queued while read-only"), "{queued}");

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
    p.set_fake_sessions("");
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
    let sessions = p.fake_sessions();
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

// ---------------------------------------------------------------------------
// TST-02b / TST-02c (Phase 1, slug tst02bc-matrix) — matrix tests coding the
// frozen SPEC-01 target and the
// TST-02b/02c lines. Tests only: no production code.
//
// Per-test status on integ/correction (base of this branch), 2026 audit:
//   GREEN today  — current code already matches the pinned matrix cell;
//                  the test closes a coverage hole (twin / sidecar / refresh
//                  cell that no test reached before).
//   RED today    — the cell is the *target*: it fails until the named fix
//                  lands, for the reason stated on the test. A red here is
//                  the acceptance signal, not a broken test.
// Missing-knob note resolved by TST-01 (now merged): the fake tmux in
// tests/common/mod.rs honours MX_FAKE_PANE_DEAD on the `-a` sweep branch
// too (`dead_val` on the pane_current_command query), and per-socket
// session state is read back through `Project::fake_sessions`, not by
// opening a state file directly.

/// Locate the on-disk record for `name` (mx saves with a space after the
/// colon, `write_record` fixtures without; compare space-free).
fn tst02_record_path(p: &Project, name: &str) -> std::path::PathBuf {
    let needle = format!("\"name\":\"{name}\"");
    for entry in fs::read_dir(state_dir(&p.dir).join("workers"))
        .unwrap()
        .flatten()
    {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        if text.replace(' ', "").contains(&needle) {
            return path;
        }
    }
    panic!("no worker record for {name}");
}

/// Byte span of the value of the first `"status"` key in a record text.
fn tst02_status_value_span(text: &str) -> (usize, usize) {
    let key = text.find("\"status\"").expect("status key in record");
    let after_key = key + "\"status\"".len();
    let open = after_key + text[after_key..].find('"').expect("status value");
    let start = open + 1;
    let end = start + text[start..].find('"').expect("status value end");
    (start, end)
}

fn tst02_disk_status(p: &Project, name: &str) -> String {
    let text = fs::read_to_string(tst02_record_path(p, name)).unwrap();
    let (start, end) = tst02_status_value_span(&text);
    text[start..end].to_string()
}

/// Hand-edit a record's persisted status, the way a record edited outside
/// mx can carry values the CLI refuses to write (`exited`, `denied`, ...).
fn tst02_set_disk_status(p: &Project, name: &str, status: &str) {
    let path = tst02_record_path(p, name);
    let text = fs::read_to_string(&path).unwrap();
    let (start, end) = tst02_status_value_span(&text);
    let mut edited = text[..start].to_string();
    edited.push_str(status);
    edited.push_str(&text[end..]);
    fs::write(path, edited).unwrap();
}

/// The `status` `list --json` reports for `name` (post-refresh label).
fn tst02_listed_status(json: &str, name: &str) -> String {
    let needle = format!("\"name\":\"{name}\"");
    let at = json
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} missing from list json: {json}"));
    let rest = &json[at..];
    let key = rest.find("\"status\":\"").expect("status in list json");
    let start = key + "\"status\":\"".len();
    let end = start + rest[start..].find('"').expect("status value end");
    rest[start..end].to_string()
}

/// The approval-deadline sidecar: `.mx/approvals/NAME` in local state mode
/// (`src/worker/approve.rs:94-96`, `project_state_dir` local arm).
fn tst02_sidecar(p: &Project, name: &str) -> std::path::PathBuf {
    state_dir(&p.dir).join("approvals").join(name)
}

fn tst02_add_general_config(p: &Project, line: &str) {
    let cfg = fs::read_to_string(state_dir(&p.dir).join("config.toml")).unwrap();
    let cfg = cfg.replacen("[general]\n", &format!("[general]\n{line}\n"), 1);
    fs::write(state_dir(&p.dir).join("config.toml"), cfg).unwrap();
}

/// Snapshot of `list --json` statuses for the given names, in order.
fn tst02_listed_statuses(p: &Project, names: &[&str]) -> Vec<String> {
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    names
        .iter()
        .map(|n| tst02_listed_status(&json, n))
        .collect()
}

/// TST-02b — a dead pane in the sweep reads `exited`, from both live
/// sources (`running`, `waiting`): SPEC-01 Refresh column, refresh.rs:121-124.
/// `MX_FAKE_PANE_DEAD` is honoured by the fake's `-a` sweep since TST-01
/// (`dead_val` on the `pane_current_command` branch), so the sweep sees both
/// sessions present but dead: the `!pane_live` arm, not absent-session.
#[test]
fn tst02_refresh_dead_pane_in_sweep_reads_exited() {
    let p = Project::new("tst02-refresh-deadpane");
    write_config(&p.dir);
    spawn_one(&p, "deadpane");
    spawn_one(&p, "deadwait");
    let (ok, _, err) = p.run(&["worker", "status", "deadwait", "waiting"]);
    assert!(ok, "{err}");
    // Precondition: both sessions exist, so the sweep sees them present
    // but dead — the `!pane_live` arm, not the absent-session arm. Written
    // as a fixture instead of read back from the legacy `sessions` file:
    // that file only exists when some earlier call in this process used
    // the default tmux server, which a no-tty runner never does.
    p.set_fake_sessions("mx-deadpane\nmx-deadwait\n");
    let sessions = p.fake_sessions();
    assert!(sessions.contains("mx-deadpane"), "{sessions}");
    assert!(sessions.contains("mx-deadwait"), "{sessions}");

    let dead = [("MX_FAKE_PANE_DEAD", "1")];
    let (ok, json, err) = p.run_env(&["worker", "list", "--json"], &dead);
    assert!(ok, "{err}");
    assert_eq!(tst02_listed_status(&json, "deadpane"), "exited", "{json}");
    assert_eq!(tst02_listed_status(&json, "deadwait"), "exited", "{json}");
}

/// TST-02b — a persisted `exited` record whose pane is alive reads
/// `waiting` (refresh.rs:125-127, SPEC-01 Refresh `exited → waiting`).
/// `exited` is synthetic and never persisted by mx itself, so it is
/// hand-edited onto the disk record (`record_io` accepts any status string).
/// GREEN today.
#[test]
fn tst02_refresh_exited_record_with_live_pane_reads_waiting() {
    let p = Project::new("tst02-refresh-exited-live");
    write_config(&p.dir);
    spawn_one(&p, "revived");
    tst02_set_disk_status(&p, "revived", "exited");
    assert_eq!(tst02_disk_status(&p, "revived"), "exited");

    assert_eq!(
        tst02_listed_statuses(&p, &["revived"]),
        ["waiting".to_string()]
    );
    // Refresh mutates only the in-memory snapshot: the disk record still
    // carries the hand-edited `exited` after the pass.
    assert_eq!(tst02_disk_status(&p, "revived"), "exited");
}

/// TST-02b — every terminal status survives an absent session unchanged
/// under refresh: done/error/paused/denied/killed stay as persisted
/// (refresh.rs judges `exited` by `can_transition(Refresh)`; terminal
/// rows get the identity cell only). `restart.rs:240-248` restore skipping them is
/// already pinned elsewhere; the refresh cell was not. GREEN today.
/// A `running` control proves the pass ran: absent session ⇒ `exited`.
#[test]
fn tst02_refresh_terminal_statuses_survive_an_absent_session() {
    let p = Project::new("tst02-refresh-terminals");
    write_config(&p.dir);
    let cases = [
        ("gone-done", "done"),
        ("gone-error", "error"),
        ("gone-paused", "paused"),
        ("gone-denied", "denied"),
        ("gone-killed", "killed"),
        ("gone-running", "running"),
    ];
    for (name, status) in cases {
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
    // No session survives the reboot: the fake state file is empty, so
    // every record takes the absent-session arm of the sweep.
    fs::write(p.dir.join("sessions"), "").unwrap();

    let listed = tst02_listed_statuses(
        &p,
        &[
            "gone-done",
            "gone-error",
            "gone-paused",
            "gone-denied",
            "gone-killed",
            "gone-running",
        ],
    );
    assert_eq!(
        listed,
        [
            "done".to_string(),
            "error".to_string(),
            "paused".to_string(),
            "denied".to_string(),
            "killed".to_string(),
            "exited".to_string(),
        ]
    );
}

/// SPEC-01 §4 (Refresh) — synthesis to `exited` is judged by
/// `can_transition(Refresh)` in both pane arms (session absent and pane
/// present-but-dead): only `running|waiting` become `exited`; `pending`
/// (approve/deny/sweep only) and an unknown hand-edited status stay
/// intact. The `running` control proves each pass ran. RED before on
/// the unknown rows (the old `!is_terminal_status` guard turned any
/// non-terminal, unknown included, into `exited`); the `pending` rows
/// pin a cell the old explicit guard already happened to cover.
#[test]
fn spec01_refresh_absent_and_dead_pane_refuse_pending_and_unknown_exited() {
    let p = Project::new("spec01-refresh-exited");
    write_config(&p.dir);
    for (name, status) in [
        ("ref-pend", "pending"),
        ("ref-bogus", "bogus"),
        ("ref-run", "running"),
    ] {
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
    // Absent-session arm: no session survives on the legacy server.
    fs::write(p.dir.join("sessions"), "").unwrap();
    assert_eq!(
        tst02_listed_statuses(&p, &["ref-pend", "ref-bogus", "ref-run"]),
        [
            "pending".to_string(),
            "bogus".to_string(),
            "exited".to_string(),
        ]
    );

    // Dead-pane arm: sessions present in the sweep, every pane dead.
    p.set_fake_sessions("mx-ref-pend\nmx-ref-bogus\nmx-ref-run\n");
    let dead = [("MX_FAKE_PANE_DEAD", "1")];
    let (ok, json, err) = p.run_env(&["worker", "list", "--json"], &dead);
    assert!(ok, "{err}");
    assert_eq!(tst02_listed_status(&json, "ref-pend"), "pending", "{json}");
    assert_eq!(tst02_listed_status(&json, "ref-bogus"), "bogus", "{json}");
    assert_eq!(tst02_listed_status(&json, "ref-run"), "exited", "{json}");
    // Refresh synthesis is in-memory only: the refused rows are intact
    // on disk too.
    assert_eq!(tst02_disk_status(&p, "ref-pend"), "pending");
    assert_eq!(tst02_disk_status(&p, "ref-bogus"), "bogus");
}

/// SPEC-01 §4 (Refresh) — the bounded turn-failure write to `error` is
/// judged by `can_transition(Refresh)` on the record re-read under the
/// lock in `registry::update`, never on the snapshot: `pending` and an
/// unknown status keep their status intact on disk and in the listing,
/// while a `running` control still becomes `error`. The abandon log
/// lines are preserved for the refused writes too (only the status
/// write is refused). RED before (the old `!is_terminal_status` guard
/// admitted both `pending -> error` and unknown -> `error`); the
/// running control is the pre-existing turn-failure behaviour, pinned
/// again here as the legitimate cell. The pending/unknown records sit
/// on a live fake session (hand-edited status), the only way the
/// diagnose write is reachable at all - a real `pending` has no pane.
#[test]
fn spec01_refresh_turn_failure_refuses_pending_and_unknown_error() {
    let p = Project::new("spec01-refresh-turnerror");
    write_config(&p.dir);
    tst02_add_general_config(&p, "turn_retry_max = 0");
    spawn_one(&p, "pendturn");
    spawn_one(&p, "bogusturn");
    spawn_one(&p, "runturn");
    tst02_set_disk_status(&p, "pendturn", "pending");
    tst02_set_disk_status(&p, "bogusturn", "bogus");

    let failed = [("MX_FAKE_PANE", "turn failed: 503 all providers failed")];
    let wait = ["worker", "wait", "--parent", "", "--timeout", "4"];
    let (ok, out, err) = p.run_env(&wait, &failed);
    assert!(ok, "{err}");
    assert!(out.contains("pendturn=pending"), "{out}");
    assert!(out.contains("bogusturn=bogus"), "{out}");
    assert!(out.contains("runturn (error)=error"), "{out}");
    assert_eq!(tst02_disk_status(&p, "pendturn"), "pending");
    assert_eq!(tst02_disk_status(&p, "bogusturn"), "bogus");
    assert_eq!(tst02_disk_status(&p, "runturn"), "error");

    let (ok, out, err) = p.run(&["log"]);
    assert!(ok, "{err}");
    assert!(out.contains("pendturn turn failed"), "{out}");
    assert!(out.contains("bogusturn turn failed"), "{out}");
    assert!(out.contains("runturn turn failed"), "{out}");
}

/// TST-02b — sending to a `paused`/`error` worker whose pane is alive
/// delivers the text and reopens the record: the message asks for another turn,
/// and only a running worker can report one.
#[test]
fn tst02_send_to_paused_and_error_live_workers_reopens_them() {
    let p = Project::new("tst02-send-terminal");
    write_config(&p.dir);
    spawn_one(&p, "sendpaused");
    spawn_one(&p, "senderror");
    let (ok, _, err) = p.run(&["worker", "status", "sendpaused", "paused"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "senderror", "error"]);
    assert!(ok, "{err}");

    for (name, settled) in [("sendpaused", "paused"), ("senderror", "error")] {
        let before = p.logged();
        let (ok, _, err) = p.run(&["worker", "send", name, "ping"]);
        assert!(ok, "send to live {settled} worker must deliver: {err}");
        let after = p.logged();
        assert!(
            after.len() > before.len() && after[before.len()..].contains("send-keys -t %"),
            "send-keys never targeted {name} by pane_id: {after}"
        );
        assert_eq!(
            tst02_disk_status(&p, name),
            "running",
            "send left a {settled} worker settled on disk"
        );
        assert_eq!(
            tst02_listed_statuses(&p, &[name]),
            ["running"],
            "send left a {settled} worker settled in list"
        );
    }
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

/// Spawn `mx` as a child (the `wait` under test) with the same scrubbed
/// environment `Project::run_env` builds, without blocking on it.
fn tst02_spawn_wait(p: &Project, args: &[&str]) -> std::process::Child {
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
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap()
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

    let mut child = tst02_spawn_wait(&p, &["worker", "wait", "waitpending", "--timeout", "20"]);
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

/// CLI-06: `mx worker children NAME` from inside a worker may only name
/// itself or a descendant -- a parent, a sibling or any other subtree is
/// outside its scope. The orchestrator (no caller identity) still names
/// anyone.
#[test]
fn worker_children_named_parent_is_scoped_to_the_caller_subtree() {
    let p = Project::new("children-scope");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &lead,
    );
    assert!(ok, "{err}");

    // The child naming its own parent is outside its subtree.
    let (ok, _, err) = p.run_env(&["worker", "children", "lead"], &[("MX_AGENT", "child")]);
    assert!(!ok, "a worker listed a parent outside its subtree");
    assert!(err.contains("outside your subtree"), "{err}");
    assert!(err.contains("lead"), "{err}");

    // The lead naming its descendant is in scope (an empty tree is fine).
    let (ok, json, err) = p.run_env(&["worker", "children", "child", "--json"], &lead);
    assert!(ok, "{err}");
    assert!(json.contains("[]"), "{json}");

    // The orchestrator names anyone, as before.
    let (ok, json, err) = p.run(&["worker", "children", "lead", "--json"]);
    assert!(ok, "{err}");
    assert!(json.contains("\"name\":\"child\""), "{json}");
}

/// CLI-05: the invalid-status message lists only settable targets --
/// `killed` is set by `mx worker kill`, never a status-write target.
#[test]
fn invalid_status_message_does_not_list_killed() {
    let p = Project::new("status-invalid-list");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "w", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "w", "bogus"]);
    assert!(!ok);
    assert!(
        err.contains("(use running, waiting, done, error, paused)"),
        "{err}"
    );
    assert!(!err.contains("killed"), "killed listed as a target: {err}");
    let (ok, _, err) = p.run(&["worker", "status", "w", "killed"]);
    assert!(!ok);
    assert!(err.contains("mx worker kill"), "{err}");
}

/// P2-8 (legacy socket): a record written before per-project sockets
/// carries `socket: ""`. Every tmux call for it must drive the server
/// the same way `Tmux::for_record` resolves it: `-L default`, never a
/// bare argv that would land on a different (unnamed) server and read
/// the worker as gone.
#[test]
fn legacy_socket_record_drives_the_default_socket_explicitly() {
    let p = Project::new("legacy-socket");
    write_config(&p.dir);
    write_record(
        &p.dir, "old.json", "old", "mx-old", "claude", "waiting", "x", "",
    );
    // The legacy server holds the session: a capture that answered "no
    // session" would prove the call landed somewhere else.
    fs::write(p.dir.join("sessions"), "mx-old\n").unwrap();
    let (ok, out, err) = p.run(&["worker", "capture", "old"]);
    assert!(ok, "{err}");
    let _ = out;
    let timeline = p.timeline();
    assert!(
        timeline
            .lines()
            .any(|l| l.starts_with("tmux -L default ") && l.contains("has-session")),
        "the legacy record's tmux calls must carry `-L default`: {timeline}"
    );
}

/// P2-9 (parked-task probes): the composer check reads the pane twice per
/// probe — the tail (`-S -<n>`) and the alternate screen (`-a`) — so a
/// probe that fired only one shape could never see a transcript that
/// scrolled or a TUI that paints the other screen. The parked-task
/// recovery must show both shapes against the pane id.
#[test]
fn parked_task_recovery_probes_both_capture_shapes() {
    let p = Project::new("parked-probes");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    // The pane still shows the payload after the burst: the task is
    // parked, the retry path runs, both capture shapes must appear.
    let (ok, _, err) = p.run_env(
        &["worker", "send", "lead", "ping"],
        &[("MX_FAKE_COMPOSER", "> ")],
    );
    assert!(!ok, "a parked message must fail the send: {err}");
    let log = p.logged();
    let is_probe = |l: &str| l.starts_with("capture-pane") && l.contains("-t %");
    let tail_probes = log.lines().filter(|l| is_probe(l) && l.contains("-S -"));
    let alt_probes = log
        .lines()
        .filter(|l| is_probe(l) && l.split_whitespace().any(|t| t == "-a"));
    assert!(
        tail_probes.clone().count() > 0,
        "the parked-task probe must read the tail: {log}"
    );
    assert!(
        alt_probes.clone().count() > 0,
        "the parked-task probe must read the alternate screen: {log}"
    );
}

/// P2-10 (defensive sweep parsing): a tmux that drops columns — the fake's
/// `MX_FAKE_LIST_PANES_TRUNCATED`, or an older tmux missing `pane_id` —
/// must still yield the session with defaults, never a misparse that
/// flips a live worker to `exited`. Combined with `MX_FAKE_PANE_DEAD`
/// the dead flag must still be read from its true column position.
#[test]
fn list_sweep_survives_a_truncated_row_and_still_reads_pane_dead() {
    let p = Project::new("sweep-truncated");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "w", "--task", "x"]);
    assert!(ok, "{err}");
    // A truncated sweep row (session column only) leaves the worker as
    // it stands: no pane detail, no exit synthesis.
    let (ok, out, err) = p.run_env(
        &["worker", "list"],
        &[("MX_FAKE_LIST_PANES_TRUNCATED", "1")],
    );
    assert!(ok, "{err}");
    assert!(out.contains("w "), "{out}");
    // A full-width row that reports dead=1 flips a running worker to
    // exited: the flag must ride the true column, not a positional
    // guess off a truncated row.
    let dead = [("MX_FAKE_PANE_DEAD", "1"), ("MX_FAKE_NO_PANE_ID", "1")];
    let (ok, out, err) = p.run_env(&["worker", "list"], &dead);
    assert!(ok, "{err}");
    assert!(
        out.contains("exited"),
        "a dead pane must be visible in the listing: {out}"
    );
    let (_, json, _) = p.run_env(&["worker", "list", "--json"], &dead);
    assert!(json.contains("\"status\":\"exited\""), "{json}");
}

/// One record read lives in the listing now: `list --name` filters, and the
/// three empty answers stay distinct — "no workers yet", "no worker matches
/// --objective X" (which used to say "No workers yet" while five ran, and
/// pointed at `spawn` instead of the typo), and "unknown worker" for a name.
#[test]
fn list_filters_and_says_which_filter_matched_nothing() {
    let p = Project::new("list-name");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["log", "--path"]);
    assert!(ok, "{err}");

    // Empty project: the original line, and only for an empty project.
    let (_, out, _) = p.run(&["worker", "list"]);
    assert!(out.contains("No workers yet"), "{out}");
    let (ok, _, err) = p.run(&["worker", "list", "--name", "ghost"]);
    assert!(!ok, "an unknown name is a typo, not an empty list");
    assert!(err.contains("unknown worker `ghost`"), "{err}");

    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alpha", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "beta", "--task", "y"]);
    assert!(ok, "{err}");

    // --name is the one-record read (the read half of `worker status`).
    let (ok, out, err) = p.run(&["worker", "list", "--name", "alpha"]);
    assert!(ok, "{err}");
    assert!(out.contains("alpha"), "{out}");
    assert!(!out.contains("beta"), "{out}");
    let (ok, out, err) = p.run(&["worker", "list", "--name", "alpha", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"name\":\"alpha\""), "{out}");
    assert!(!out.contains("\"name\":\"beta\""), "{out}");

    // A filter that matches nothing says so, and names the filter.
    let (ok, out, err) = p.run(&["worker", "list", "--objective", "nope"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("No worker matches --objective `nope`"),
        "{out}"
    );
    assert!(!out.contains("No workers yet"), "{out}");
}

/// `mx config` is the page a reader opens to find out *which* file to fix, and
/// the state directory is the path every other command points into (`mx log`,
/// `mx objective`, the brief). It used to be missing, and the parse error used
/// to be the end of the command instead of its answer.
#[test]
fn config_names_the_state_dir_and_survives_a_broken_config() {
    let p = Project::new("config-broken");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "{err}");
    assert!(out.contains("state dir"), "{out}");
    assert!(out.contains("project file"), "{out}");

    // A config the parser rejects: the paths still print, and the error stays
    // the one sanitized stderr line every command emits.
    // An unterminated value: the parser cannot load this file at all.
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        "[general]\nsession_prefix = \"mx-\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["config"]);
    assert!(!ok, "a broken config must not read as healthy");
    assert!(out.contains("project file"), "{out}");
    assert!(out.contains("state dir"), "{out}");
    assert_eq!(err.lines().count(), 1, "one error is one line: {err:?}");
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

/// `--open` on a team whose members are all pending used to attach to the first
/// one unconditionally: there is no session, so it failed the whole batch and
/// suggested `restart`, which refuses a pending worker. It now says so.
#[test]
fn spawn_team_open_survives_a_fully_pending_team() {
    let p = Project::new("team-open-pending");
    write_config(&p.dir);
    let cfg = fs::read_to_string(state_dir(&p.dir).join("config.toml")).unwrap();
    fs::write(
        state_dir(&p.dir).join("config.toml"),
        cfg.replacen("[general]\n", "[general]\ndefault_approve = true\n", 1),
    )
    .unwrap();
    let spec = r#"{"workers":[{"name":"m1","task":"a"},{"name":"m2","task":"b"}]}"#;
    fs::write(p.dir.join("spec.json"), spec).unwrap();
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", "spec.json", "--open"]);
    assert!(ok, "a pending batch must not fail on --open: {err}");
    assert!(
        !err.contains("restart"),
        "the old suggestion was unactionable: {err}"
    );
    // Both members are recorded and waiting, with no session to attach to.
    let (_, list, _) = p.run(&["worker", "list", "--json"]);
    assert_eq!(list.matches("\"status\":\"pending\"").count(), 2, "{list}");
    // The batch is reported, not silently dropped.
    assert!(out.contains("\"created\""), "{out}");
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

/// `worker open --print`/`--json` is the scriptable form: an agent has no tty
/// to attach with, and the record already carries the session and the socket.
#[test]
fn worker_open_can_print_its_target_instead_of_attaching() {
    let p = Project::new("open-print");
    write_config(&p.dir);
    spawn_one(&p, "target");
    let (ok, out, err) = p.run(&["worker", "open", "target", "--print"]);
    assert!(ok, "{err}");
    assert_eq!(out.lines().next(), Some("mx-target"), "{out}");
    let (ok, out, err) = p.run(&["worker", "open", "target", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"name\":\"target\""), "{out}");
    assert!(out.contains("\"session\":\"mx-target\""), "{out}");
    assert!(out.contains("\"socket\":\""), "{out}");
    // The bare form still attaches (the fake tmux records the attempt).
    let (ok, _, err) = p.run(&["worker", "open", "target"]);
    assert!(ok, "{err}");
}

/// `mx doctor` names the one command that fixes a project with no installed
/// instructions block, and stops warning once it is there.
#[test]
fn doctor_points_at_install_when_the_block_is_missing() {
    let p = Project::new("doctor-install");
    write_config(&p.dir);
    let (ok, out, _err) = p.run(&["doctor"]);
    assert!(ok, "a missing block is a warning, not a failure: {out}");
    assert!(out.contains("no <!-- mx:begin --> block"), "{out}");
    assert!(out.contains("mx install claude"), "{out}");
    let (ok, _, err) = p.run(&["install", "claude"]);
    assert!(ok, "{err}");
    let (ok, out, _err) = p.run(&["doctor"]);
    assert!(ok);
    assert!(!out.contains("no <!-- mx:begin -->"), "{out}");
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
