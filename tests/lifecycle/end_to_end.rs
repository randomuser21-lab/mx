use crate::common::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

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
    if !running_as_root("the read-only send") {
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
    }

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
