use crate::common::*;
use crate::helpers::record_text_field;
use std::fs;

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
