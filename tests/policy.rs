mod common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
#[test]
fn spawn_records_sandbox_and_tool_policy() {
    let p = Project::new("limits");
    write_config(&p.dir);
    // A sandbox profile whose wrapper is `true`: the launch is recorded, not
    // executed, by the fake tmux.
    let cfg = fs::read_to_string(p.dir.join(".mx/config.toml")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        format!("{cfg}\n[sandboxes.box]\ncommand = \"true\"\nread_only = [\"/\"]\nwritable = [\"{{dir}}\"]\n"),
    )
    .unwrap();
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "audit",
        "--task",
        "look",
        "--sandbox",
        "box",
        "--mx-tools",
        "parent-only",
    ]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"sandbox\":\"box\""), "{json}");
    assert!(json.contains("\"mx_tools\":[\"message_parent\"]"), "{json}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("true --die-with-parent"), "{command}");

    // Restart without options keeps both.
    let (ok, _, err) = p.run(&["worker", "restart", "audit"]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("true --die-with-parent"), "{command}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"mx_tools\":[\"message_parent\"]"), "{json}");

    // Explicit release restores the unrestricted behaviour.
    let (ok, _, err) = p.run(&[
        "worker",
        "restart",
        "audit",
        "--sandbox",
        "none",
        "--mx-tools",
        "all",
    ]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(!command.contains("true --die-with-parent"), "{command}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"sandbox\":\"\""), "{json}");
    assert!(json.contains("\"mx_tools\":null"), "{json}");
}

/// A sandboxed spawn must leave the status channel it binds on disk. The
/// leftover-self-report cleanup used to run after the sandbox had created the
/// channel, deleting the bind source and failing every sandboxed launch with
/// "bwrap: Can't find source path .../status/<name>.status".
#[test]
fn sandboxed_spawn_leaves_the_bound_status_channel() {
    let p = Project::new("status-bind");
    write_config(&p.dir);
    let cfg = fs::read_to_string(p.dir.join(".mx/config.toml")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        format!("{cfg}\n[sandboxes.box]\ncommand = \"true\"\nread_only = [\"/\"]\n"),
    )
    .unwrap();
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "audit",
        "--task",
        "look",
        "--sandbox",
        "box",
    ]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    let status_dir = p.dir.join(".mx/status");
    let channels: Vec<PathBuf> = fs::read_dir(&status_dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert_eq!(
        channels.len(),
        1,
        "expected exactly one status channel in {}",
        status_dir.display()
    );
    assert!(
        command.contains(channels[0].to_str().unwrap()),
        "the wrapper must bind the channel that exists: {command}"
    );
}

/// mx worker list must merge a sandboxed worker's self-report even without a
/// Prime worker: the no-config shortcut read the status channel from the
/// current directory instead of the project root, so the report was invisible.
#[test]
fn list_merges_a_status_channel_without_prime_workers() {
    let p = Project::new("status-merge");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "quiet", "--task", "x"]);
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
    let future = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 5;
    fs::write(&channel, format!("done\n{future}\n")).unwrap();
    // Run from a directory that is not the project root: the no-config
    // shortcut used to merge the channel relative to the current directory.
    let mut command = Command::new(mx());
    command
        .args([
            "--root",
            p.dir.to_str().unwrap(),
            "worker",
            "list",
            "--json",
        ])
        .current_dir(std::env::temp_dir())
        .env(
            "PATH",
            format!(
                "{}:{}",
                p.dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
    scrub_worker_env(&mut command);
    command
        .env("MX_STATE_MODE", "local")
        .env("MX_STATE_HOME", p.dir.join("state-home"));
    let out = command.output().unwrap();
    let json = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(json.contains("\"status\":\"done\""), "{json}");
    assert!(!channel.exists(), "the merged channel must be consumed");
}

/// mx sandbox test must exist, reject an unknown profile, and report a
/// profile it cannot verify instead of passing it.
#[test]
fn sandbox_test_reports_profiles_and_unknown_names() {
    let p = Project::new("sandbox-test");
    write_config(&p.dir);
    // No profiles yet: nothing was tested, so the command fails rather than
    // reporting a pass a script would read as verified isolation.
    let (ok, out, err) = p.run(&["sandbox", "test"]);
    assert!(!ok, "an empty sweep must not read as a pass: {out} {err}");
    // An unknown profile is a hard error, not a silent skip.
    let (ok, _, err) = p.run(&["sandbox", "test", "nope"]);
    assert!(!ok);
    assert!(err.contains("unknown sandbox"), "{err}");
    // A profile that resolves but cannot be verified must report a failure.
    let cfg = fs::read_to_string(p.dir.join(".mx/config.toml")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        format!("{cfg}\n[sandboxes.box]\ncommand = \"true\"\nread_only = [\"/\"]\n"),
    )
    .unwrap();
    let (ok, out, err) = p.run(&["sandbox", "test"]);
    assert!(!ok, "an unverifiable profile must fail: {out} {err}");
    assert!(out.contains("sandbox box"), "{out}");
    assert!(out.contains("worker dir writable"), "{out}");
    let (_, json, _) = p.run(&["sandbox", "test", "box", "--json"]);
    assert!(json.contains("\"profile\":\"box\""), "{json}");
    // The probe never survives a run: no record, no leftover session.
    let (_, list, _) = p.run(&["worker", "list", "--json"]);
    assert_eq!(list.trim(), "[]", "{list}");
    // Help advertises the command instead of calling it missing.
    let (_, help, _) = p.run(&["sandbox", "--help"]);
    assert!(help.contains("mx sandbox test"), "{help}");
}

#[test]
fn unknown_sandbox_and_tool_name_are_rejected() {
    let p = Project::new("limits-bad");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "a",
        "--task",
        "x",
        "--sandbox",
        "nope",
    ]);
    assert!(!ok);
    assert!(err.contains("unknown sandbox"), "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "b",
        "--task",
        "x",
        "--mx-tools",
        "bogus",
    ]);
    assert!(!ok);
    assert!(err.contains("unknown mx tool"), "{err}");
}

#[test]
fn restricted_worker_cannot_use_other_mx_commands() {
    let p = Project::new("policy-cli");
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
        "parent-only",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    let (ok, out, err) = p.run_env(&["worker", "send", "lead", "hi"], &env);
    assert!(ok, "{err}");
    assert!(out.is_empty() || out.contains("lead"), "{out}");
    let (ok, _, err) = p.run_env(&["worker", "list"], &env);
    assert!(!ok);
    assert!(err.contains("list_workers"), "{err}");
    // Reading the inbox is reading a worker's report, so it needs the same
    // capability as `capture`.
    let (ok, _, err) = p.run_env(&["worker", "inbox", "child"], &env);
    assert!(!ok);
    assert!(err.contains("read_worker"), "{err}");
    let (ok, _, err) = p.run_env(&["worker", "inbox", "--all"], &env);
    assert!(!ok);
    assert!(err.contains("read_worker"), "{err}");
    // A parent-only worker cannot spawn at all, so it cannot widen anything.
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "grand",
            "--task",
            "z",
            "--mx-tools",
            "all",
        ],
        &env,
    );
    assert!(!ok);
    assert!(err.contains("spawn_worker"), "{err}");
    // MX_AGENT disappears inside some harness subagents; MX_WORKER is the
    // documented fallback, and the CLI gate must read it too.
    let fallback = [("MX_WORKER", "child"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "list"], &fallback);
    assert!(!ok, "MX_WORKER must not lose the policy gate");
    assert!(err.contains("list_workers"), "{err}");
    let (ok, _, err) = p.run_env(&["list"], &fallback);
    assert!(!ok, "the legacy alias must be gated under MX_WORKER too");
    assert!(err.contains("list_workers"), "{err}");
}

#[test]
fn a_child_may_narrow_but_never_widen_its_parent_policy() {
    let p = Project::new("policy-inherit");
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
        "spawn_worker,message_parent",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    // Not in the parent's allowed set.
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "grand",
            "--task",
            "z",
            "--mx-tools",
            "all",
        ],
        &env,
    );
    assert!(!ok);
    assert!(err.contains("widens"), "{err}");
    // A narrower request succeeds and inherits the parent's restriction.
    let (ok, _, err) = p.run_env(&["worker", "spawn", "--name", "grand", "--task", "z"], &env);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        json.contains("\"name\":\"grand\"")
            && json.contains("\"mx_tools\":[\"spawn_worker\",\"message_parent\"]"),
        "{json}"
    );
}

#[test]
fn mcp_hides_and_refuses_tools_outside_the_policy() {
    let p = Project::new("policy-mcp");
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
        "parent-only",
    ]);
    assert!(ok, "{err}");
    // MX_TOOLS is tamperable inside the sandbox; the record wins.
    let env = [("MX_AGENT", "child"), ("MX_TOOLS", "all")];
    let listed = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
    );
    assert!(listed.contains("message_parent"), "{listed}");
    assert!(!listed.contains("spawn_worker"), "{listed}");
    assert!(!listed.contains("list_workers"), "{listed}");
    // The feedback box is never gated, not even for a parent-only worker.
    assert!(listed.contains("report_feedback"), "{listed}");
    let refused = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":{}}}\n",
    );
    assert!(
        refused.contains("not available to this worker"),
        "{refused}"
    );
    assert!(refused.contains("message_parent"), "{refused}");
}

#[test]
fn init_creates_config_and_orchestrator_notes() {
    let p = Project::new("init");
    let (ok, out, err) = p.run(&["init"]);
    assert!(ok, "{}", err);
    assert!(out.contains("created"));
    assert!(p.dir.join(".mx/config.toml").exists());
    assert!(p.dir.join(".mx/ORCHESTRATOR.md").exists());
    let cfg = fs::read_to_string(p.dir.join(".mx/config.toml")).unwrap();
    assert!(cfg.contains("[harnesses.claude]"));
    assert!(cfg.contains("prompt = \"{task}\""));
    // The generated Codex block must not repeat the silent-stall bug: without
    // approval flags a worker waits on its first command, and without
    // --no-alt-screen capture only sees the visible screen.
    let codex = cfg.split("[harnesses.codex]").nth(1).unwrap();
    let codex = codex.split("[harnesses.").next().unwrap();
    for flag in [
        "\"-a\"",
        "\"never\"",
        "\"-s\"",
        "\"workspace-write\"",
        "\"--no-alt-screen\"",
    ] {
        assert!(codex.contains(flag), "{flag} missing from:\n{codex}");
    }
}

/// An agent probing the interface before spawning work must get the real
/// option lists from mx itself. The generic command index is what sent a
/// worker into the mx source tree during a live preflight.
#[test]
fn help_is_specific_and_survives_a_bare_project() {
    let p = Project::new("help");
    // No config, no init: help is static text and must answer anyway.
    let (ok, out, err) = p.run(&["worker", "spawn", "--help"]);
    assert!(ok, "{err}");
    for needle in [
        "--sandbox, -S NAME",
        "--mx-tools SPEC",
        "--harness, -H NAME",
        "--objective, -O NAME",
    ] {
        assert!(out.contains(needle), "{needle} missing from:\n{out}");
    }
    // `mx objective` is a top-level command with its own page, and it answers
    // before any config is loaded like every other static page.
    let (ok, out, _) = p.run(&["objective", "--help"]);
    assert!(ok);
    assert!(out.contains("mx objective write NAME"), "{out}");
    assert!(out.contains(".mx/objectives/<slug>.md"), "{out}");
    let (ok, out, _) = p.run(&["objective", "write", "--help"]);
    assert!(ok);
    assert!(out.contains("--force"), "{out}");
    let (ok, out, _) = p.run(&["sandbox", "--help"]);
    assert!(ok);
    assert!(out.contains("[sandboxes.NAME]"), "{out}");
    assert!(out.contains("Not implemented yet"), "{out}");
    // The flags the sandbox spec asks for are named as missing instead of
    // failing as typos, so a preflight can record the gap and move on.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "x", "--brief", "/tmp/b"]);
    assert!(!ok);
    assert!(err.contains("not implemented yet"), "{err}");
    // `inbox` is a real subcommand now: a bare call without a name or --all
    // must fail on usage, not on a not-implemented note.
    let (ok, _, err) = p.run(&["worker", "inbox"]);
    assert!(!ok);
    assert!(!err.contains("not implemented"), "{err}");
    assert!(err.contains("--all"), "{err}");
    let (ok, out, _) = p.run(&["worker", "inbox", "--help"]);
    assert!(ok);
    assert!(out.contains("--since CURSOR"), "{out}");
    let (ok, out, _) = p.run(&["worker", "submit-result", "--help"]);
    assert!(ok);
    assert!(out.contains("--blocked TEXT"), "{out}");
    let (ok, _, err) = p.run(&["worker", "rm", "--purge", "x"]);
    assert!(!ok);
    assert!(err.contains("not implemented yet"), "{err}");
}

#[test]
fn failures_land_in_the_project_log_and_mx_log_reads_them() {
    let p = Project::new("log");
    write_config(&p.dir);
    let log_path = p.dir.join(".mx/mx.log");
    // A project that has not failed yet has no log; asking is not an error.
    let (ok, out, err) = p.run(&["log"]);
    assert!(ok, "{err}");
    assert!(out.contains("(empty)"), "{out}");
    assert!(!log_path.exists());

    // A command that fails must leave the reason behind, not just on stderr.
    let (ok, _, err) = p.run(&["worker", "capture", "ghost"]);
    assert!(!ok);
    assert!(err.contains("unknown worker"), "{err}");
    let logged = fs::read_to_string(&log_path).unwrap();
    assert!(logged.contains(" error cli "), "{logged}");
    assert!(logged.contains("unknown worker `ghost`"), "{logged}");
    // The reproduction line is in the entry itself: a later session must not
    // have to guess which command wrote it.
    assert!(logged.contains("cmd=worker capture ghost"), "{logged}");
    // Exactly one event per failure: a multi-line error must not forge more.
    assert_eq!(logged.lines().count(), 1, "{logged}");

    let (ok, out, err) = p.run(&["log", "--lines", "5"]);
    assert!(ok, "{err}");
    assert!(out.contains("unknown worker `ghost`"), "{out}");

    let (ok, out, _) = p.run(&["log", "--path"]);
    assert!(ok);
    assert_eq!(out.trim(), log_path.display().to_string());

    let (ok, out, err) = p.run(&["log", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"path\""), "{out}");
    assert!(out.contains("unknown worker"), "{out}");

    // The log is a diagnostic, never a new failure mode: a root without a
    // state directory must not create one just to record an error.
    let bare = Project::new("log-bare");
    let (ok, _, _) = bare.run(&["worker", "capture", "ghost"]);
    assert!(!ok);
    assert!(!bare.dir.join(".mx").exists());
    let (ok, _, err) = bare.run(&["log"]);
    assert!(!ok);
    assert!(err.contains("run mx init"), "{err}");
}

#[test]
fn spawn_list_capture_and_kill() {
    let p = Project::new("lifecycle");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["spawn", "--name", "reviewer", "--task", "check the parser"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx-reviewer"));
    assert!(p.dir.join(".mx/workers").exists());
    let log = p.logged();
    assert!(log.contains("new-session -d -s mx-reviewer -c"));
    // The whole spawn environment is the contract a worker (and the native
    // extensions) read to learn who it is: dropping or renaming any one of the
    // eleven MX_* variables would silently change a worker's identity, lineage,
    // project, binary, socket or tool policy and no other assertion would
    // notice. `build_envs` chains one `set-environment` per variable into a
    // single tmux call, so pin the full argv in order, with its resolved value.
    let marker = "set-environment -t =mx-reviewer ";
    let start = log
        .find(marker)
        .expect("spawn must set the session environment");
    let end = log[start..]
        .find("\nrespawn-pane")
        .map(|i| start + i)
        .expect("the environment chain ends where the pane is respawned");
    let env: Vec<(&str, &str)> = log[start..end]
        .split(marker)
        .skip(1)
        .map(|seg| {
            // Each pair but the last is followed by the chained ` ; ` separator.
            let seg = seg.trim();
            let seg = seg.strip_suffix(';').unwrap_or(seg).trim_end();
            // An empty value leaves the bare key after the separator trims.
            let (key, value) = seg.split_once(' ').unwrap_or((seg, ""));
            (key, value)
        })
        .collect();
    let keys: Vec<&str> = env.iter().map(|(k, _)| *k).collect();
    assert_eq!(
        keys,
        [
            "MX_AGENT",
            "MX_WORKER",
            "MX_AGENT_SESSION",
            "MX_ORCHESTRATOR",
            "MX_PROJECT",
            "MX_PARENT",
            "MX_DEPTH",
            "MX_BRIEF",
            "MX_BIN",
            "MX_TMUX_SOCKET",
            "MX_TOOLS",
        ],
        "spawn must export exactly the documented environment, in order; log was:\n{log}"
    );
    let value = |key: &str| -> &str {
        env.iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or_else(|| panic!("missing {key}; log was:\n{log}"))
    };
    // A direct spawn from the orchestrator: the worker's own name, no parent,
    // depth 0, the unrestricted tool policy and the project it was started in.
    assert_eq!(value("MX_AGENT"), "reviewer");
    assert_eq!(value("MX_WORKER"), "reviewer");
    assert_eq!(value("MX_AGENT_SESSION"), "mx-reviewer");
    assert_eq!(value("MX_ORCHESTRATOR"), "");
    assert_eq!(value("MX_PARENT"), "");
    assert_eq!(value("MX_DEPTH"), "0");
    assert_eq!(value("MX_TOOLS"), "all");
    // Run-specific values are checked against what the harness resolved, never
    // hardcoded: the project root, the binary under test and the tmux server
    // the fake tmux was actually driven on.
    assert_eq!(value("MX_PROJECT"), p.dir.display().to_string());
    assert_eq!(value("MX_BIN"), mx().display().to_string());
    let socket = p.socket_log();
    let socket = socket.lines().next().unwrap_or_default();
    assert_eq!(value("MX_TMUX_SOCKET"), socket);
    // The brief is the worker's rendered instructions: it names this worker
    // and its directory, carries the result-reporting channel, and closes on
    // the (empty) lineage.
    let brief = value("MX_BRIEF");
    assert!(
        brief.starts_with(&format!(
            "You are mx worker reviewer working in {}.",
            p.dir.display()
        )),
        "brief was:\n{brief}"
    );
    assert!(
        brief.contains("mx worker submit-result --summary"),
        "brief was:\n{brief}"
    );
    assert!(
        brief.ends_with("Parent: none (root). Orchestrator session: unknown."),
        "brief was:\n{brief}"
    );
    assert!(log.contains("echo --fake"), "log was:\n{log}");
    // Claude Code is wired per worker: a private MCP file plus
    // --strict-mcp-config, so no unrelated project server reaches the session.
    assert!(log.contains("--mcp-config="), "log was:\n{log}");
    assert!(log.contains("--strict-mcp-config"), "log was:\n{log}");
    assert!(log.contains("mcp__mx__*"), "log was:\n{log}");
    assert!(
        log.contains("check the parser") && log.contains("mx workers"),
        "log was:\n{log}"
    );

    let (ok, out, err) = p.run(&["list"]);
    assert!(ok, "{err}");
    assert!(out.contains("reviewer"));
    assert!(out.contains("running"));
    assert!(out.contains("check the parser"));

    let (ok, out, err) = p.run(&["list", "--json"]);
    assert!(ok, "{err}");
    assert!(out.trim().starts_with('['));
    assert!(out.contains("\"session\":\"mx-reviewer\""));

    let (ok, out, err) = p.run(&["capture", "reviewer"]);
    assert!(ok, "{err}");
    assert!(out.contains("hello from fake pane"));

    let (ok, _, err) = p.run(&["status", "reviewer", "done"]);
    assert!(ok, "{err}");
    let (_, out, _) = p.run(&["list", "--json"]);
    assert!(out.contains("\"status\":\"done\""));

    let (ok, _, err) = p.run(&["kill", "reviewer"]);
    assert!(ok, "{err}");
    let (_, out, _) = p.run(&["list"]);
    assert!(out.contains("killed"));
}

/// A worker record is untrusted display data: an escape sequence in the task
/// must not reach the terminal through any human output path. `list` printed
/// the record verbatim, so a task could hijack the clipboard (OSC 52), plant a
/// hyperlink (OSC 8) or retitle the window (OSC 0).
#[test]
fn legacy_aliases_respect_the_worker_policy() {
    let p = Project::new("policy-alias");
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
        "parent-only",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(&["list"], &env);
    assert!(!ok, "mx list must not bypass the policy");
    assert!(err.contains("list_workers"), "{err}");
    let (ok, _, err) = p.run_env(&["kill", "lead"], &env);
    assert!(!ok, "mx kill must not bypass the policy");
    assert!(err.contains("not allowed"), "{err}");
}

/// F2: the tmux pane identifies the caller, so unsetting MX_AGENT/MX_WORKER
/// does not turn a restricted worker into the orchestrator.
#[test]
fn the_tmux_pane_keeps_a_restricted_worker_identified() {
    let p = Project::new("policy-pane");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "child",
        "--task",
        "x",
        "--mx-tools",
        "parent-only",
    ]);
    assert!(ok, "{err}");
    // The fake tmux answers the pane lookup with the last created session,
    // which is `child`; no MX_AGENT or MX_WORKER is present in this env.
    let env = [("MX_TMUX_SOCKET", "mx-test"), ("TMUX_PANE", "%0")];
    let (ok, _, err) = p.run_env(&["worker", "list"], &env);
    assert!(!ok, "the pane must identify the restricted worker");
    assert!(err.contains("list_workers"), "{err}");
}

/// `restore`, `install`, `init`, `mcp install` and `sandbox test` are spawns or
/// project writers with no MCP tool behind them. A restricted worker must not
/// reach the ones that fall through the policy map, and must not recreate dead
/// sessions (`restore`) or probe new ones (`sandbox test`) either.
#[test]
fn restricted_worker_cannot_install_restore_or_probe() {
    let p = Project::new("policy-admin");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "child",
        "--task",
        "x",
        "--mx-tools",
        "parent-only",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    for args in [
        vec!["restore"],
        vec!["install", "codex"],
        vec!["init"],
        vec!["mcp", "install"],
        vec!["sandbox", "test", "box"],
    ] {
        let (ok, _, err) = p.run_env(&args, &env);
        assert!(!ok, "{args:?} must be refused for a restricted worker");
        assert!(err.contains("is not allowed"), "{args:?}: {err}");
        assert!(err.contains("may use: message_parent"), "{args:?}: {err}");
    }
}

/// F3: `mx back` and `mx worker open` are one `navigate` capability.
#[test]
fn back_and_open_require_the_navigate_tool() {
    let p = Project::new("policy-navigate");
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
        "set_worker_status",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child")];
    let (ok, _, err) = p.run_env(&["back", "mx-lead"], &env);
    assert!(!ok, "mx back must be gated");
    assert!(err.contains("navigate"), "{err}");
    let (ok, _, err) = p.run_env(&["worker", "open", "lead"], &env);
    assert!(!ok, "mx worker open must be gated");
    assert!(err.contains("navigate"), "{err}");
    // The orchestrator is not gated.
    let (ok, _, err) = p.run(&["back", "mx-lead"]);
    assert!(ok, "{err}");
    // `navigate` composes with the other policy names.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "nav",
        "--task",
        "z",
        "--mx-tools",
        "set_worker_status,navigate",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "nav")];
    let (ok, _, err) = p.run_env(&["back", "mx-lead"], &env);
    assert!(ok, "{err}");
}

/// F4: `set_worker_status:self` is enforced for both the CLI and MCP.
#[test]
fn set_worker_status_self_is_enforced_on_both_surfaces() {
    let p = Project::new("policy-self");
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
        "set_worker_status:self",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child")];
    let (ok, _, err) = p.run_env(&["worker", "status", "done"], &env);
    assert!(ok, "a worker may still report itself: {err}");
    let (ok, _, err) = p.run_env(&["worker", "status", "lead", "done"], &env);
    assert!(!ok, "another target must be refused");
    assert!(
        err.contains("does not allow setting another worker's status"),
        "{err}"
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        json.contains("\"mx_tools\":[\"set_worker_status:self\"]"),
        "{json}"
    );

    let listed = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
    );
    assert!(listed.contains("set_worker_status"), "{listed}");
    assert!(!listed.contains("list_workers"), "{listed}");
    assert_eq!(
        listed.matches("\"inputSchema\"").count(),
        2,
        "tools/list must expose the allowed tool plus the always-on feedback box: {listed}"
    );
    assert!(listed.contains("report_feedback"), "{listed}");
    let self_ok = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"child\",\"status\":\"waiting\"}}}\n",
    );
    assert!(self_ok.contains("\"isError\":false"), "{self_ok}");
    let refused = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"lead\",\"status\":\"done\"}}}\n",
    );
    assert!(
        refused.contains("does not allow setting another worker's status"),
        "{refused}"
    );
    assert!(refused.contains("\"isError\":true"), "{refused}");

    // The plain form keeps the historical any-target behaviour.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "wide",
        "--task",
        "w",
        "--mx-tools",
        "set_worker_status",
    ]);
    assert!(ok, "{err}");
    let wide = [("MX_AGENT", "wide")];
    let (ok, _, err) = p.run_env(&["worker", "status", "lead", "done"], &wide);
    assert!(ok, "the plain policy still allows another target: {err}");

    // The two spellings cannot be combined.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "both",
        "--task",
        "x",
        "--mx-tools",
        "set_worker_status,set_worker_status:self",
    ]);
    assert!(!ok);
    assert!(err.contains("cannot be combined"), "{err}");
}

/// F2: the MCP policy comes from the host-side record, never MX_TOOLS, and a
/// record deleted while the worker still runs denies every tool.
#[test]
fn mcp_policy_survives_a_bogus_mx_tools_and_a_deleted_record() {
    let p = Project::new("policy-record");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "child",
        "--task",
        "y",
        "--mx-tools",
        "parent-only",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child"), ("MX_TOOLS", "all")];
    let listed = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
    );
    assert!(listed.contains("message_parent"), "{listed}");
    assert!(
        !listed.contains("list_workers"),
        "MX_TOOLS must not widen the record policy: {listed}"
    );

    let (ok, _, err) = p.run(&["worker", "kill", "child", "--forget"]);
    assert!(ok, "{err}");
    let emptied = mcp_call(
        &p,
        &[("MX_AGENT", "child")],
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
    );
    assert!(
        emptied.contains("report_feedback"),
        "a worker with no tools must still be able to report a problem: {emptied}"
    );
    assert_eq!(
        emptied.matches("\"inputSchema\"").count(),
        1,
        "the feedback box must be the only tool left: {emptied}"
    );
}
