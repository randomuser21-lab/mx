use crate::common::*;
use crate::helpers::{tst02_disk_status, tst02_listed_statuses};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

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
    // Until something is typed, every locate of the lead's pane is followed by
    // a respawn, on the server the locate asked (`-L SOCKET list-panes ...`).
    let wrapper = format!(
        r#"#!/bin/sh
listing= typing= pane_id= target= prev=
for arg in "$@"; do
  case $arg in
    list-panes) listing=1 ;;
    send-keys|paste-buffer|load-buffer) typing=1 ;;
    *pane_id*) pane_id=1 ;;
  esac
  if [ "$prev" = -t ]; then target=$arg; fi
  prev=$arg
done
{real} "$@"
code=$?
if [ -n "$typing" ]; then
  : > {typed}
elif [ -n "$listing$pane_id" ] && [ ! -e {typed} ]; then
  case $target in
    =mx-lead|=mx-lead:*)
      if [ "$1" = -L ]; then set -- -L "$2"; else set --; fi
      {real} "$@" respawn-pane -k -t =mx-lead: -c . true >/dev/null 2>&1 ;;
  esac
fi
exit $code
"#,
        real = shell_quote(&real.display().to_string()),
        typed = shell_quote(&typed.display().to_string()),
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
    if running_as_root("a send without its locks") {
        return;
    }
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
