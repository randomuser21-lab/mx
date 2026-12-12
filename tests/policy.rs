#![warn(unfulfilled_lint_expectations)]

// Long scenario functions are the shape of these suites: one test, one
// documented story. The length is the documentation, not a smell.
#![expect(clippy::too_many_lines)]
mod common;

use common::*;
use std::fmt::Write as _;
use std::fs;
use std::process::Command;
#[test]
fn spawn_records_tool_policy() {
    let p = Project::new("limits");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "audit",
        "--task",
        "look",
        "--mx-tools",
        "parent-only",
    ]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"mx_tools\":[\"message_parent\"]"), "{json}");

    // Restart without options keeps it.
    let (ok, _, err) = p.run(&["worker", "restart", "audit"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"mx_tools\":[\"message_parent\"]"), "{json}");

    // Explicit release restores the unrestricted behaviour.
    let (ok, _, err) = p.run(&["worker", "restart", "audit", "--mx-tools", "all"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"mx_tools\":null"), "{json}");
}

/// mx worker list must merge a worker's self-report even without a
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

/// A worker controls `.mx/status/`: a symlink to /dev/zero or an oversized
/// file planted there must not stall the 2 s refresh. `merge_status_channels_into`
/// refuses both (a symlink via `O_NOFOLLOW`, an oversized file via the 4 KiB cap)
/// instead of reopening the path and reading forever.
#[test]
fn status_channel_symlink_and_huge_file_do_not_hang() {
    let p = Project::new("status-toctou");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "quiet", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "loud", "--task", "y"]);
    assert!(ok, "{err}");
    let stems: Vec<String> = fs::read_dir(p.dir.join(".mx/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .map(|path| path.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    assert_eq!(stems.len(), 2, "two records expected");
    let status_dir = p.dir.join(".mx/status");
    fs::create_dir_all(&status_dir).unwrap();
    // A symlink to /dev/zero: a plain `read_to_string` by path never reaches EOF.
    std::os::unix::fs::symlink("/dev/zero", status_dir.join(format!("{}.status", stems[0])))
        .unwrap();
    // An oversized regular file: past the 4 KiB cap, so it is skipped.
    fs::write(
        status_dir.join(format!("{}.status", stems[1])),
        "done\n".to_string() + &"x".repeat(8192),
    )
    .unwrap();

    // Build the command by hand so a regression that hangs fails this test
    // instead of blocking the whole suite forever.
    let path = format!(
        "{}:{}",
        p.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(mx());
    command
        .args([
            "--root",
            p.dir.to_str().unwrap(),
            "worker",
            "list",
            "--json",
        ])
        .current_dir(&p.dir)
        .env("PATH", path)
        .env("MX_STATE_MODE", "local")
        .env("MX_STATE_HOME", p.dir.join("state-home"));
    scrub_worker_env(&mut command);
    let mut child = command.spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match child.try_wait().unwrap() {
            Some(_) => break,
            None if std::time::Instant::now() > deadline => {
                let _ = child.kill();
                panic!("mx worker list hung on a planted status channel");
            }
            None => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
    // Both channels are refused and cleaned up.
    assert!(
        !status_dir.join(format!("{}.status", stems[0])).exists(),
        "the symlink channel must be consumed"
    );
    assert!(
        !status_dir.join(format!("{}.status", stems[1])).exists(),
        "the oversized channel must be consumed"
    );
}

#[test]
fn unknown_tool_name_is_rejected() {
    let p = Project::new("limits-bad");
    write_config(&p.dir);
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
    // Spawned by `lead`, so the child's record parent is `lead`: the
    // `send` classification below reads that record (ID-06), and the
    // `MX_PARENT` in the env is no longer what makes `lead` the parent.
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "child",
            "--task",
            "y",
            "--mx-tools",
            "parent-only",
        ],
        &[("MX_AGENT", "lead")],
    );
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
    // MX_TOOLS is tamperable by the worker; the record wins.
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
        "--mx-tools SPEC",
        "--harness, -H HARNESS",
        "--objective, -O NAME",
    ] {
        assert!(out.contains(needle), "{needle} missing from:\n{out}");
    }
    // `mx objective` is a top-level command with its own page, and it answers
    // before any config is loaded like every other static page.
    let (ok, out, _) = p.run(&["objective", "--help"]);
    assert!(ok);
    assert!(out.contains("mx objective write NAME"), "{out}");
    assert!(out.contains("directory of the project state directory (`mx config` prints that directory;"), "{out}");
    let (ok, out, _) = p.run(&["objective", "write", "--help"]);
    assert!(ok);
    assert!(out.contains("--force"), "{out}");
    // The flags mx does not implement are named as missing instead of failing
    // as typos, so a preflight can record the gap and move on.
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

/// Decode one fake-tmux log segment into argv tokens: bare tokens as-is,
/// single-quoted spans with `\\n`/`\\t`/`\\r`/`\\\\` escapes and embedded
/// `'\\''` quotes. See `FAKE_TMUX_SCRIPT` in tests/common/mod.rs.
fn unquote_tokens(segment: &str) -> Vec<String> {
    let chars: Vec<char> = segment.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let mut token = String::new();
        while i < chars.len() && !chars[i].is_whitespace() {
            if chars[i] == '\'' {
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\''
                        && chars.get(i + 1) == Some(&'\\')
                        && chars.get(i + 2) == Some(&'\'')
                        && chars.get(i + 3) == Some(&'\'')
                    {
                        token.push('\'');
                        i += 4;
                    } else if chars[i] == '\'' {
                        i += 1;
                        break;
                    } else if chars[i] == '\\'
                        && matches!(chars.get(i + 1), Some('n' | 't' | 'r' | '\\'))
                    {
                        token.push(match chars[i + 1] {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            _ => '\\',
                        });
                        i += 2;
                    } else {
                        token.push(chars[i]);
                        i += 1;
                    }
                }
            } else {
                token.push(chars[i]);
                i += 1;
            }
        }
        tokens.push(token);
    }
    tokens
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
    assert!(
        log.contains("new-session -d -s mx-reviewer -c"),
        "the launch must carry the working directory: {log}"
    );
    // The exact argv shape is the contract: `-c` followed by the spawn's
    // directory as one unquoted-safe path token.
    let dir_arg = format!("new-session -d -s mx-reviewer -c {}", p.dir.display());
    assert!(
        log.contains(&dir_arg),
        "`-c` must name the spawn directory exactly: {log}"
    );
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
    // The fake logs argv shell-quoted (see `FAKE_TMUX_SCRIPT`), so decode
    // the chained invocation token by token instead of splitting on
    // spaces: values such as the brief carry spaces, and an empty value
    // is the token `''`. A token is bare, single-quoted, or a mix joined
    // at an embedded `'\\''`; inside quotes `\\n`, `\\t`, `\\r` and
    // `\\\\` are escapes.
    let tokens = unquote_tokens(&log[start..end]);
    assert!(
        tokens.first().is_some_and(|token| token == "set-environment"),
        "env chain must start at set-environment: {tokens:?}"
    );
    let mut env: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "set-environment" {
            // `set-environment -t =mx-reviewer KEY [VALUE]`; a missing
            // value reads as the chained `;` separator (or end of line).
            let key = tokens.get(i + 3).cloned().unwrap_or_default();
            let value = match tokens.get(i + 4) {
                Some(value) if value != ";" => value.clone(),
                _ => String::new(),
            };
            env.push((key, value));
        }
        i += 1;
    }
    let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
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
            .find(|(k, _)| k == key).map_or_else(|| panic!("missing {key}; log was:\n{log}"), |(_, v)| v.as_str())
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
    // `socket_log` is one entry per invocation now, and default-server
    // calls are empty lines; the spawn ran on the first named socket.
    let socket = socket.lines().find(|line| !line.is_empty()).unwrap_or_default();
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

/// F2: the tmux pane identifies the caller, so unsetting `MX_AGENT/MX_WORKER`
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
    // The pane identifies the caller by its controlling tty: run on a real pty
    // and let the fake `list-panes` report that pty for the last created
    // session (`child`). No MX_AGENT or MX_WORKER is present in this env.
    // The fake keeps state per socket now, so ask on the socket the spawn
    // actually ran on (the first named entry in the socket log) instead of
    // an arbitrary name the shared-state fake used to answer for.
    let socket = p
        .socket_log()
        .lines()
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_string();
    assert!(!socket.is_empty(), "spawn never named a tmux socket");
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_FAKE_PANE_TTY", "1"),
    ];
    let (ok, out, _) = p.run_pty_env(&["worker", "list"], &env);
    assert!(!ok, "the pane must identify the restricted worker");
    assert!(out.contains("list_workers"), "{out}");
}

/// `restore`, `install`, `init` and `mcp install` are spawns or project writers
/// with no MCP tool behind them. A restricted worker must not reach the ones
/// that fall through the policy map, and must not recreate dead sessions
/// (`restore`) either.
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
    let (ok, out, err) = p.run_env(&["worker", "status", "done"], &env);
    assert!(ok, "a worker may still write its own status: {err}");
    // The write lands and exits 0, and the one completion protocol is named
    // once: `status done` reports no result, so it is not a way to finish.
    assert!(out.contains("child done"), "{out}");
    assert!(
        out.contains("to report a result use `mx worker submit-result`"),
        "{out}"
    );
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
    // LC-01 (SPEC-01): the child already reported `done` above, and a
    // settled worker cannot move again (`done -> waiting` is refused) -
    // the self-service probe is the legal identity write `done -> done`.
    let self_ok = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"child\",\"status\":\"done\"}}}\n",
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

/// F2: the MCP policy comes from the host-side record, never `MX_TOOLS`, and a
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

/// `mx mcp --self NAME` states the caller's name in argv, so it must never be
/// the source of the policy: a restricted worker relaunching mx as an MCP
/// server with a richer `--self` used to inherit that name's policy — the CLI
/// gate refused the same worker while its own MCP server handed it every tool.
/// The declared name is now cross-checked against the process's real identity.
#[test]
fn mcp_self_flag_cannot_borrow_another_workers_policy() {
    let p = Project::new("policy-mcp-self");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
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

    // Declared `lead`, resolved `child`: refused, and the refusal names both.
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
    let (ok, out, err) = p.run_stdin(&["mcp", "--self", "lead", "--parent", "lead"], request, &env);
    assert!(!ok, "the borrowed identity must be refused: {out}");
    assert!(err.contains("--self lead"), "{err}");
    assert!(err.contains("child"), "{err}");

    // Declared and resolved agree: the server starts, but the policy is still
    // the caller's own record — `spawn_worker` stays out of reach.
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"pwn\",\"task\":\"x\"}}}\n"
    );
    let (ok, out, err) =
        p.run_stdin(&["mcp", "--self", "child", "--parent", "lead"], request, &env);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("spawn_worker"), "{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(!json.contains("\"name\":\"pwn\""), "the spawn went through: {json}");
}

/// A process with no resolvable identity has no `--self` either: the flag is
/// written by mx's spawn wiring inside the worker's session, where the pane tty
/// resolves the caller. Accepting it bare would let a worker strip its own
/// identity and re-declare any name.
#[test]
fn mcp_self_flag_needs_a_resolvable_identity() {
    let p = Project::new("policy-mcp-self-bare");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
    let (ok, out, err) = p.run_stdin(&["mcp", "--self", "lead", "--parent", ""], request, &[]);
    assert!(!ok, "a bare --self must be refused: {out}");
    assert!(err.contains("no worker identity"), "{err}");
}

/// BASE-02 (A) / ID-01: the CLI spawn lineage must come from the caller
/// resolved by its tmux pane, not from the environment alone. A restricted
/// worker whose `MX_AGENT`/`MX_WORKER` were scrubbed (the documented harness
/// subagent case) is still pane-identified for the policy gate, but today
/// `infer_parent` reads only the env, so its grandchild is reparented to the
/// root and `--mx-tools all` widens past the caller's restriction. Expected
/// once ID-01 lands: the widening spawn is refused, and a spawn with no
/// explicit policy inherits the caller's restriction under the caller.
#[test]
fn pane_caller_spawn_lineage_survives_scrubbed_identity_env() {
    let p = Project::new("policy-pane-lineage");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "child",
        "--task",
        "x",
        "--mx-tools",
        "spawn_worker,message_parent",
    ]);
    assert!(ok, "{err}");
    // No MX_AGENT, MX_WORKER or MX_PARENT here: `run_pty_env` scrubs them and
    // this env adds only the pane markers, as in
    // `the_tmux_pane_keeps_a_restricted_worker_identified`. The fake
    // `list-panes` reports this process's pty for the only session (`child`).
    // The fake keeps state per socket (TST-01): ask on the spawn socket.
    let socket = tst03_spawn_socket(&p);
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_FAKE_PANE_TTY", "1"),
    ];
    let (ok, out, err) = p.run_pty_env(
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
    assert!(
        !ok,
        "a pane-identified restricted caller must not spawn an unrestricted \
         grandchild by scrubbing its identity env: {out} {err}"
    );
    assert!(
        format!("{out}{err}").contains("widens"),
        "the refusal must name the widening: {out} {err}"
    );
    // No explicit policy: the grandchild stays under the caller and inherits
    // the caller's restriction instead of becoming a root worker.
    let (ok, out, err) = p.run_pty_env(
        &["worker", "spawn", "--name", "grand2", "--task", "z"],
        &env,
    );
    assert!(ok, "{out} {err}");
    let (ok, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{json}");
    assert!(
        !json.contains("\"name\":\"grand\""),
        "the widening spawn must leave no record: {json}"
    );
    let segment = json
        .split("\"name\":\"grand2\"")
        .nth(1)
        .expect("grand2 record must exist");
    let segment = segment.split("\"name\":").next().unwrap_or(segment);
    assert!(
        segment.contains("\"parent\":\"child\""),
        "grand2 must be parented to the pane caller, not the root: {segment}"
    );
    assert!(
        segment.contains("\"mx_tools\":[\"spawn_worker\",\"message_parent\"]"),
        "grand2 must inherit the caller's restriction: {segment}"
    );
}

/// BASE-02 (B) / ID-03: a pane whose caller's record was deleted must stay
/// restricted to nothing, never fall back to the orchestrator. The pane tty
/// still matches a live session, but `worker_for_session` finds no record;
/// today that resolves to `None` (orchestrator) when a controlling tty is
/// present, so `list` succeeds again after the unlink. Expected once ID-03
/// lands: every gated verb stays refused for the record-less pane caller.
#[test]
fn pane_caller_with_deleted_record_stays_restricted() {
    let p = Project::new("policy-pane-deleted-record");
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
    // The fake keeps state per socket (TST-01): ask on the spawn socket.
    let socket = tst03_spawn_socket(&p);
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_FAKE_PANE_TTY", "1"),
    ];
    // Control: while the record exists the pane identifies the restricted
    // worker and `list` is refused.
    let (ok, out, err) = p.run_pty_env(&["worker", "list"], &env);
    assert!(!ok, "control: the pane must identify the restricted worker");
    assert!(
        format!("{out}{err}").contains("list_workers"),
        "control refusal must name the capability: {out} {err}"
    );
    // Unlink the caller's record only: the tmux session (and therefore the
    // pane tty match) stays alive in the fake's state.
    let record = fs::read_dir(p.dir.join(".mx/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .find(|path| {
            // On-disk records are pretty-printed (`"name": "child"`), unlike
            // the compact `list --json` output other tests search.
            fs::read_to_string(path).is_ok_and(|content| {
                content.contains("\"name\": \"child\"")
                    || content.contains("\"name\":\"child\"")
            })
        })
        .expect("child record must exist before deletion");
    fs::remove_file(&record).unwrap();
    let (ok, out, err) = p.run_pty_env(&["worker", "list"], &env);
    assert!(
        !ok,
        "a pane with no record must be restricted to nothing, not treated as \
         the orchestrator: {out} {err}"
    );
    assert!(
        format!("{out}{err}").contains("list_workers"),
        "the refusal must name the capability: {out} {err}"
    );
    let (ok, out, err) = p.run_pty_env(
        &[
            "worker",
            "spawn",
            "--name",
            "pwn",
            "--task",
            "x",
            "--mx-tools",
            "all",
        ],
        &env,
    );
    assert!(
        !ok,
        "a record-less pane caller must not spawn unrestricted workers: {out} {err}"
    );
}

/// BASE-02 (C) / ID-02: `spawn-team` must parent its members to the resolved
/// caller, never to whatever `MX_PARENT` claims. Today the CLI takes the
/// members' parent from the caller's env verbatim, so under a restricted
/// lead with `MX_PARENT` naming the (unrestricted) root, a member asking for
/// `--mx-tools all` is created under the root instead of being refused for
/// widening the lead. Expected once ID-02 lands: `all` is refused, and a
/// member with no explicit policy inherits the lead's restriction.
#[test]
fn spawn_team_members_inherit_the_caller_not_the_spoofed_mx_parent() {
    let p = Project::new("policy-team-parent-spoof");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "rootlead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "lead",
        "--task",
        "y",
        "--mx-tools",
        "spawn_team,spawn_worker,message_parent",
    ]);
    assert!(ok, "{err}");
    // The caller is the restricted lead; the env claims its parent (the
    // unrestricted root) as the members' parent.
    let env = [("MX_AGENT", "lead"), ("MX_PARENT", "rootlead")];
    let spec = p.dir.join("team.json");
    fs::write(
        &spec,
        r#"{"workers":[{"name":"member","task":"x","mx_tools":"all"}]}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run_env(
        &["worker", "spawn-team", "--file", spec.to_str().unwrap()],
        &env,
    );
    assert!(
        !ok,
        "a member asking for `all` under a restricted lead must be refused \
         even when MX_PARENT names the root: {out} {err}"
    );
    assert!(err.contains("widens"), "{err}");
    // No explicit member policy: inherit the lead, not the spoofed parent.
    fs::write(&spec, r#"{"workers":[{"name":"member2","task":"x"}]}"#).unwrap();
    let (ok, out, err) = p.run_env(
        &["worker", "spawn-team", "--file", spec.to_str().unwrap()],
        &env,
    );
    assert!(ok, "{out} {err}");
    let (ok, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{json}");
    assert!(
        !json.contains("\"name\":\"member\""),
        "the widening member must leave no record: {json}"
    );
    let segment = json
        .split("\"name\":\"member2\"")
        .nth(1)
        .expect("member2 record must exist");
    let segment = segment.split("\"name\":").next().unwrap_or(segment);
    assert!(
        segment.contains("\"parent\":\"lead\""),
        "member2 must be parented to the caller lead, not MX_PARENT: {segment}"
    );
    assert!(
        segment.contains("\"spawn_team\"") && segment.contains("\"spawn_worker\""),
        "member2 must inherit the lead's restriction: {segment}"
    );
    assert!(
        !segment.contains("\"mx_tools\":null"),
        "member2 must not be unrestricted: {segment}"
    );
}

/// BASE-02 / TM-01 (probe, tmux 3.8, isolated socket `mxbase02tm01`): a
/// `return_key` of exactly `;` is passed to `bind-key` as a bare argv
/// element, which real tmux parses as a command separator:
/// `bind-key -T prefix ';' run-shell ...` exits 1 with "too few arguments"
/// and binds nothing (default `\;` untouched, the run-shell did not fire at
/// bind time). Config validation today rejects whitespace/quotes in
/// `return_key` but not `;`. Expected once TM-01 lands: the config is
/// refused, the key is dropped, or it reaches tmux escaped (`\;`).
#[test]
fn tmux_return_key_semicolon_is_refused_or_escaped() {
    let p = Project::new("policy-tm01-semicolon");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        r#"
[general]
default_harness = "claude"
session_prefix = "mx-"
status_hint = false
return_key = ";"
orchestrator_session = "work"

[harnesses.claude]
label = "Claude Code"
command = "echo"
args = ["--fake"]
prompt = "{task}"
"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "spawn", "--name", "main", "--task", "x"]);
    let log = p.logged();
    // `bind-key` anywhere: the subcommand now carries a `--` guard after
    // the verb, so matching the bare verb is the stable filter.
    let bind_lines: Vec<&str> = log.lines().filter(|line| line.contains("bind-key")).collect();
    assert!(
        !ok || bind_lines
            .iter()
            .all(|line| !line.contains("prefix ; run-shell")),
        "return_key=';' reached tmux as a bare command separator: \
         ok={ok} out={out} err={err} bind={bind_lines:?}"
    );
}

/// BASE-02 / TM-01 (probe, tmux 3.8, isolated socket `mxbase02tm01`): the
/// orchestrator name is stored in `@mx_return` and expanded by the
/// prefix-key `run-shell` (`tmux switch-client -t =#{@mx_return}`) with no
/// quoting. Setting `@mx_return` to `evil;touch /tmp/mx-base02-tm01-pwned;#`
/// and firing that exact run-shell string with a session target created the
/// marker file. `orchestrator_session` has no charset validation today, so
/// that value flows from the config into the tmux argv verbatim. Expected
/// once TM-01 lands: such a name is refused, or never reaches `@mx_return`
/// unquoted.
#[test]
fn tmux_return_target_orchestrator_name_carries_no_shell_syntax() {
    let p = Project::new("policy-tm01-orchestrator");
    fs::create_dir_all(p.dir.join(".mx")).unwrap();
    fs::write(
        p.dir.join(".mx/config.toml"),
        r#"
[general]
default_harness = "claude"
session_prefix = "mx-"
status_hint = false
return_key = "O"
orchestrator_session = "evil;touch pwned;#"

[harnesses.claude]
label = "Claude Code"
command = "echo"
args = ["--fake"]
prompt = "{task}"
"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "spawn", "--name", "main", "--task", "x"]);
    let log = p.logged();
    let payload_lines: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("@mx_return evil;touch pwned;#"))
        .collect();
    assert!(
        !ok || payload_lines.is_empty(),
        "the orchestrator name reached @mx_return (and thus a run-shell) \
         unquoted: ok={ok} out={out} err={err} payload_lines={payload_lines:?}"
    );
}

/// ID-06 / send: the `message_parent` vs `message_worker` class comes from
/// the resolved caller's record parent, never from `MX_PARENT`. A
/// parent-only child whose record parent is `lead` reaches `lead` even
/// when the env claims `peer` as its parent, and the same spoof cannot
/// reclassify a message to `peer` as a parent message.
#[test]
fn spoofed_mx_parent_does_not_reclassify_send() {
    let p = Project::new("policy-send-spoof");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "peer", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "child",
            "--task",
            "x",
            "--mx-tools",
            "parent-only",
        ],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    // The record says the parent is `lead`; the env claims `peer`.
    let spoof = [("MX_AGENT", "child"), ("MX_PARENT", "peer")];
    let (ok, _, err) = p.run_env(&["worker", "send", "lead", "hi"], &spoof);
    assert!(ok, "the record parent must win over MX_PARENT: {err}");
    let (ok, _, err) = p.run_env(&["worker", "send", "peer", "hi"], &spoof);
    assert!(!ok, "a spoofed MX_PARENT must not reclassify a peer send");
    assert!(err.contains("message_worker"), "{err}");
}

/// ID-06 / status: the one-word shorthand writes the resolved pane caller,
/// not the worker `MX_AGENT` names. The pane identifies `child`; the env
/// spoofs `lead`; `status done` must land on `child` alone.
#[test]
fn pane_caller_status_shorthand_writes_itself_not_the_env_name() {
    let p = Project::new("policy-status-spoof");
    write_config(&p.dir);
    // `child` is spawned first on purpose: the fake `list-panes` reports
    // the caller's pty for every session in creation order and the first
    // tty match decides, so the pane must resolve to `child` here.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "child",
        "--task",
        "x",
        "--mx-tools",
        "set_worker_status:self",
    ]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    // The fake keeps state per socket (TST-01): ask on the spawn socket.
    let socket = tst03_spawn_socket(&p);
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_FAKE_PANE_TTY", "1"),
        ("MX_AGENT", "lead"),
    ];
    let (ok, out, err) = p.run_pty_env(&["worker", "status", "done"], &env);
    let combined = format!("{out}{err}");
    assert!(ok, "the pane caller writes its own status: {combined}");
    assert!(combined.contains("child done"), "{combined}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    let lead = json
        .split("\"name\":\"lead\"")
        .nth(1)
        .expect("lead record")
        .split("\"name\":")
        .next()
        .unwrap_or_default();
    assert!(
        !lead.contains("\"status\":\"done\""),
        "the spoofed env name must not receive the write: {lead}"
    );
    // And the no-argument read defaults to the pane caller's own record.
    let (ok, out, err) = p.run_pty_env(&["worker", "status"], &env);
    let combined = format!("{out}{err}");
    assert!(ok, "{combined}");
    assert!(combined.contains("child"), "{combined}");
}

/// ID-04 / DEC-C: a no-tty caller with no env claim is treated as the
/// orchestrator, but never silently on a mutation. The CLI warns on a
/// spawn (and stays quiet on a read); a bare MCP server warns at startup
/// and still serves every tool. `--self` refusal without a resolvable
/// identity is pinned by `mcp_self_flag_needs_a_resolvable_identity`.
#[test]
fn no_tty_caller_is_a_warned_orchestrator_on_mutations() {
    let p = Project::new("policy-notty-warn");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "orphan", "--task", "x"]);
    assert!(ok, "{err}");
    assert!(
        err.contains("identity unresolved"),
        "a no-tty spawn must warn: {err}"
    );
    let (ok, _, err) = p.run(&["worker", "list"]);
    assert!(ok, "{err}");
    assert!(
        !err.contains("identity unresolved"),
        "a read must stay quiet: {err}"
    );
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
    let (ok, out, err) = p.run_stdin(&["mcp"], request, &[]);
    assert!(ok, "{err}");
    assert!(
        err.contains("identity unresolved"),
        "a bare MCP server must warn at startup: {err}"
    );
    assert!(out.contains("spawn_worker"), "{out}");
}

/// ID-03/04, no-tty claimed name with no record: the claim alone buys
/// nothing on either surface - CLI `list` and MCP tools both stay empty.
#[test]
fn claimed_worker_without_a_record_stays_restricted_no_tty() {
    let p = Project::new("policy-ghost-claim");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "ghost")];
    let (ok, _, err) = p.run_env(&["worker", "list"], &env);
    assert!(!ok, "a claimed name with no record must not read as orchestrator");
    assert!(err.contains("list_workers"), "{err}");
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
    let (ok, out, err) = p.run_stdin(&["mcp"], request, &env);
    assert!(ok, "{err}");
    assert!(
        !out.contains("\"name\":\"spawn_worker\""),
        "a ghost claim must get no gated MCP tool: {out}"
    );
    assert!(out.contains("report_feedback"), "{out}");
}

/// ID-03 sentinel, remaining open-looking surfaces: `submit-result` is
/// refused by the empty policy (its exemption needs a resolved worker)
/// and `feedback prune` refuses a caller with no record, while the pane
/// still matches a live session.
#[test]
fn pane_caller_with_deleted_record_cannot_submit_or_prune_feedback() {
    let p = Project::new("policy-pane-deleted-submit-prune");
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
    // The fake keeps state per socket (TST-01): ask on the spawn socket.
    let socket = tst03_spawn_socket(&p);
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_FAKE_PANE_TTY", "1"),
    ];
    let record = fs::read_dir(p.dir.join(".mx/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .find(|path| {
            fs::read_to_string(path).is_ok_and(|content| {
                content.contains("\"name\": \"child\"")
                    || content.contains("\"name\":\"child\"")
            })
        })
        .expect("child record must exist before deletion");
    fs::remove_file(&record).unwrap();
    let (ok, out, err) = p.run_pty_env(
        &["worker", "submit-result", "child", "--summary", "x"],
        &env,
    );
    let combined = format!("{out}{err}");
    assert!(
        !ok,
        "a record-less pane caller must not submit a result: {combined}"
    );
    let (ok, out, err) = p.run_pty_env(&["feedback", "prune"], &env);
    let combined = format!("{out}{err}");
    assert!(!ok, "a record-less pane caller must not prune feedback");
    assert!(
        combined.contains("only the orchestrator prunes"),
        "{combined}"
    );
}

/// TST-03 helpers (SPEC-02 §6 rows 4, 5, 8 and 16): the named socket a
/// fixture spawn actually ran on, as in
/// `the_tmux_pane_keeps_a_restricted_worker_identified`. The per-session
/// `pane-ttys` map (`Project::set_pane_tty`) gives the *other* sessions a
/// distinct tty; a session with no map entry falls back to
/// `MX_FAKE_PANE_TTY=1`, i.e. the pty of the mx process under test.
/// Effective uid the way `util::socket_dir` derives it (`/proc/self/status`,
/// `0` when unreadable), so a fixture can build the `tmux-<uid>` socket dir
/// under a controlled `TMPDIR`.
fn current_uid() -> u32 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0)
}

fn tst03_spawn_socket(p: &Project) -> String {
    let socket = p
        .socket_log()
        .lines()
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_string();
    assert!(!socket.is_empty(), "spawn never named a tmux socket");
    socket
}

/// Run `mx mcp` on a real pty with one request line on stdin. `run_pty_env`
/// cannot feed stdin, so the request is redirected from a file inside the
/// pty shell: the controlling tty is unchanged (identity reads
/// `/proc/self/stat`, not fd 0), so pane resolution sees the real pty.
fn tst03_run_pty_mcp(
    p: &Project,
    args: &[&str],
    request: &str,
    envs: &[(&str, &str)],
) -> (bool, String, String) {
    let request_file = p.dir.join("tst03-mcp-request.jsonl");
    fs::write(&request_file, request).unwrap();
    let path = format!(
        "{}:{}",
        p.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut inner = shell_quote(&mx().display().to_string());
    for a in args {
        inner.push(' ');
        inner.push_str(&shell_quote(a));
    }
    let _ = write!(inner, " < {}", shell_quote(&request_file.display().to_string()));
    let mut command = Command::new("script");
    command
        .args(["-qec", &inner, "/dev/null"])
        .current_dir(&p.dir)
        .env("PATH", path);
    scrub_worker_env(&mut command);
    command.env("MX_STATE_MODE", "local");
    command.env("MX_STATE_HOME", p.dir.join("state-home"));
    command.env("HOME", p.dir.join("test-home"));
    for (key, value) in envs {
        command.env(key, value);
    }
    let out = command.output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// TST-03 (SPEC-02 §6 row 4): a restricted child's pane tty beats
/// `MX_AGENT=lead`. The per-session map pins `mx-lead` to a tty that is not
/// the caller's, while `mx-child` has no entry and therefore reports the
/// caller's own pty (`MX_FAKE_PANE_TTY=1`). Two lead-only actions must be
/// refused with the child's restrictions, not the spoofed lead's: writing
/// another worker's status (`set_worker_status:self`, row 4's status form)
/// and spawning an unrestricted child (the widening check).
#[test]
fn tst03_child_pane_tty_beats_lead_env_on_lead_only_actions() {
    let p = Project::new("policy-tst03-child-beats-lead-env");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "child",
        "--task",
        "x",
        "--mx-tools",
        "spawn_worker,set_worker_status:self",
    ]);
    assert!(ok, "{err}");
    let socket = tst03_spawn_socket(&p);
    p.clear_pane_ttys();
    p.set_pane_tty("mx-lead", "/dev/pts/9871");
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_FAKE_PANE_TTY", "1"),
        ("MX_AGENT", "lead"),
    ];
    // Status of another worker: allowed for `lead`, self-only for `child`.
    let (ok, out, err) = p.run_pty_env(&["worker", "status", "lead", "done"], &env);
    let combined = format!("{out}{err}");
    assert!(
        !ok,
        "the pane child must not write the spoofed lead's status: {combined}"
    );
    assert!(
        combined.contains("does not allow setting another worker's status"),
        "the refusal must be the self-only status gate: {combined}"
    );
    // Spawn with `all`: a root/lead caller may widen, the pane child may not.
    let (ok, out, err) = p.run_pty_env(
        &[
            "worker",
            "spawn",
            "--name",
            "grand",
            "--task",
            "x",
            "--mx-tools",
            "all",
        ],
        &env,
    );
    let combined = format!("{out}{err}");
    assert!(
        !ok,
        "the pane child must not spawn an unrestricted grandchild: {combined}"
    );
    assert!(
        combined.contains("widens"),
        "the refusal must name the widening: {combined}"
    );
    let (ok, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{json}");
    assert!(
        !json.contains("\"name\":\"grand\""),
        "the widening spawn must leave no record: {json}"
    );
    let lead = json
        .split("\"name\":\"lead\"")
        .nth(1)
        .expect("lead record")
        .split("\"name\":")
        .next()
        .unwrap_or_default();
    assert!(
        !lead.contains("\"status\":\"done\""),
        "the spoofed env name must not receive the status write: {lead}"
    );
}

/// TST-03 (SPEC-02 §6 row 5): a present controlling tty that matches no
/// pane, plus `MX_AGENT=<restricted worker>`, resolves to the orchestrator
/// and the env is ignored. Pinned merged semantics, read in
/// `src/worker/identity.rs` (`resolve_caller`: `PaneLookup::NoMatch` =>
/// `Caller::Orchestrator`; `policy_for_caller`: orchestrator => `all()`)
/// and `src/commands/policy.rs` (`warn_if_unresolved_no_tty` only fires for
/// `NoTty { env_name: None }`): this is neither a mutation refusal nor the
/// DEC-C no-tty warning - it is a *silent* orchestrator. That matches
/// SPEC-02 §3 step 2 and §6 row 5, so this test pins it green rather than
/// documenting a spec contradiction.
#[test]
fn tst03_unmatched_tty_ignores_worker_env_and_is_silent_orchestrator() {
    let p = Project::new("policy-tst03-unmatched-tty-env");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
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
    let socket = tst03_spawn_socket(&p);
    // Both panes report a tty, neither is the caller's real pty.
    p.clear_pane_ttys();
    p.set_pane_tty("mx-lead", "/dev/pts/9871");
    p.set_pane_tty("mx-child", "/dev/pts/9872");
    // The slow path must find a readable socket dir (T1: an enumeration
    // failure is fail-closed, never the orchestrator). Prepare one under a
    // controlled TMPDIR instead of depending on the host's real socket dir;
    // the fake tmux answers for the dummy socket name.
    let tmpdir = p.dir.join("tst03-unmatched-tmpdir");
    let sock_dir = tmpdir.join(format!("tmux-{}", current_uid()));
    fs::create_dir_all(&sock_dir).unwrap();
    fs::write(sock_dir.join("fake-sock"), "").unwrap();
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_AGENT", "child"),
        ("TMPDIR", tmpdir.to_str().unwrap()),
    ];
    // Read: a `parent-only` child would be refused `list_workers`.
    let (ok, out, err) = p.run_pty_env(&["worker", "list"], &env);
    let combined = format!("{out}{err}");
    assert!(ok, "unmatched tty must ignore MX_AGENT=child: {combined}");
    assert!(combined.contains("child"), "{combined}");
    // Mutation: allowed as the orchestrator, silently (no DEC-C warning,
    // which is reserved for a no-tty claim-less caller), and parented to
    // the explicit root "" instead of the env-named child.
    let (ok, out, err) = p.run_pty_env(
        &["worker", "spawn", "--name", "root2", "--task", "x"],
        &env,
    );
    let combined = format!("{out}{err}");
    assert!(ok, "unmatched-tty orchestrator may spawn: {combined}");
    assert!(
        !combined.contains("identity unresolved"),
        "an unmatched tty is Orchestrator, not the warned NoTty case: {combined}"
    );
    let (ok, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{json}");
    let segment = json
        .split("\"name\":\"root2\"")
        .nth(1)
        .expect("root2 record must exist");
    let segment = segment.split("\"name\":").next().unwrap_or(segment);
    assert!(
        segment.contains("\"parent\":\"\""),
        "root2 must be a root spawn, not a child of MX_AGENT: {segment}"
    );
}

/// T1 fail-open regression: a trapped `TMPDIR` (socket dir absent/unreadable)
/// must never resolve the caller to the orchestrator. Red on the base by
/// code reading: with no `MX_TMUX_SOCKET`, `caller_from_pane_tty` returned
/// `PaneLookup::NoMatch` when `read_dir(socket_dir())` failed
/// (`src/worker/identity.rs`), and `NoMatch` maps to `Caller::Orchestrator`
/// whose policy is `all()` - so `list` succeeded and an unrestricted spawn
/// was allowed from a pane whose identity simply could not be enumerated.
#[test]
fn trapped_tmpdir_pty_is_restricted_never_orchestrator() {
    let p = Project::new("policy-trapped-tmpdir");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    // Deliberately not created: the socket dir under this TMPDIR is absent.
    let trapped = p.dir.join("missing-tmpdir");
    let env = [("TMPDIR", trapped.to_str().unwrap())];
    let (ok, out, err) = p.run_pty_env(&["worker", "list"], &env);
    let combined = format!("{out}{err}");
    assert!(
        !ok,
        "a trapped TMPDIR must not resolve to the orchestrator: {combined}"
    );
    assert!(combined.contains("list_workers"), "{combined}");
    let (ok, out, err) = p.run_pty_env(
        &[
            "worker",
            "spawn",
            "--name",
            "pwn",
            "--task",
            "x",
            "--mx-tools",
            "all",
        ],
        &env,
    );
    let combined = format!("{out}{err}");
    assert!(
        !ok,
        "a trapped TMPDIR must not spawn unrestricted workers: {combined}"
    );
    assert!(combined.contains("spawn_worker"), "{combined}");
    let (ok, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{json}");
    assert!(
        !json.contains("\"name\":\"pwn\""),
        "the trapped-TMPDIR spawn must leave no record: {json}"
    );
}

/// T1 fail-open regression: tmux enumeration failures must never read as
/// "no pane matches". Red on the base by code reading: the slow path used
/// `pane_ttys()` (`Option`, errors collapsed to `None`) and skipped every
/// failing socket, so a heap of failures ended in `PaneLookup::NoMatch` =>
/// `Caller::Orchestrator` => `all()`. Here every `list-panes` fails with a
/// non-absent error (`MX_FAKE_LIST_PANES_FAIL=1`) over a prepared socket
/// dir, so enumeration is attempted and fails on every socket.
#[test]
fn failing_pane_enumeration_pty_is_restricted_never_orchestrator() {
    let p = Project::new("policy-panes-fail");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let tmpdir = p.dir.join("panes-fail-tmpdir");
    let sock_dir = tmpdir.join(format!("tmux-{}", current_uid()));
    fs::create_dir_all(&sock_dir).unwrap();
    fs::write(sock_dir.join("fake-sock"), "").unwrap();
    let env = [
        ("TMPDIR", tmpdir.to_str().unwrap()),
        ("MX_FAKE_LIST_PANES_FAIL", "1"),
    ];
    let (ok, out, err) = p.run_pty_env(&["worker", "list"], &env);
    let combined = format!("{out}{err}");
    assert!(
        !ok,
        "failing pane enumeration must not resolve to the orchestrator: {combined}"
    );
    assert!(combined.contains("list_workers"), "{combined}");
}

/// TST-03 (SPEC-02 §6 rows 8-9): under a real pty, `mx mcp --self <richer>`
/// is cross-checked by `with_identity` against the pane-resolved caller
/// (`src/mcp/mod.rs`). The pane resolves `child`; `--self lead` must be
/// refused naming both, while the matching `--self child` control on the
/// same pty plumbing is accepted and serves the child's tools.
#[test]
fn tst03_mcp_self_mismatch_under_real_pty_refused_match_accepted() {
    let p = Project::new("policy-tst03-mcp-self-pty");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "child",
        "--task",
        "x",
        "--mx-tools",
        "spawn_worker,message_parent",
    ]);
    assert!(ok, "{err}");
    let socket = tst03_spawn_socket(&p);
    p.clear_pane_ttys();
    p.set_pane_tty("mx-lead", "/dev/pts/9871");
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_FAKE_PANE_TTY", "1"),
    ];
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
    let (ok, out, err) =
        tst03_run_pty_mcp(&p, &["mcp", "--self", "lead", "--parent", ""], request, &env);
    let combined = format!("{out}{err}");
    assert!(
        !ok,
        "a --self richer than the pane caller must be refused: {combined}"
    );
    assert!(
        combined.contains("refusing `--self lead`"),
        "the refusal must name the declared flag: {combined}"
    );
    assert!(
        combined.contains("resolves to `child`"),
        "the refusal must name the pane-resolved child: {combined}"
    );
    // Control: the same pty, the matching declaration, is accepted.
    let (ok, out, err) = tst03_run_pty_mcp(
        &p,
        &["mcp", "--self", "child", "--parent", "lead"],
        request,
        &env,
    );
    let combined = format!("{out}{err}");
    assert!(ok, "a --self matching the pane caller must be accepted: {combined}");
    assert!(combined.contains("\"name\":\"spawn_worker\""), "{combined}");
}

/// TST-03 (SPEC-02 §6 row 16): with two sessions carrying distinct pane
/// ttys in the fake's per-session map, the first (and only) tty match
/// decides. Phase A pins `mx-lead` (created first) to a foreign tty and
/// leaves `mx-child` on the caller's pty: the restricted child resolves
/// and `list` is refused, even though `MX_AGENT=lead` and lead is listed
/// first. Phase B flips the map - `mx-child` foreign, `mx-lead` on the
/// caller's pty - and the same command now resolves the unrestricted
/// lead and succeeds. Creation order alone therefore decides nothing;
/// the matching tty does.
#[test]
fn tst03_first_matching_tty_decides_between_distinct_pane_ttys() {
    let p = Project::new("policy-tst03-first-match-tty");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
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
    let socket = tst03_spawn_socket(&p);
    let env = [
        ("MX_TMUX_SOCKET", socket.as_str()),
        ("TMUX_PANE", "%0"),
        ("MX_FAKE_PANE_TTY", "1"),
        ("MX_AGENT", "lead"),
    ];
    // Phase A: only mx-child reports the caller's tty.
    p.clear_pane_ttys();
    p.set_pane_tty("mx-lead", "/dev/pts/9871");
    let (ok, out, err) = p.run_pty_env(&["worker", "list"], &env);
    let combined = format!("{out}{err}");
    assert!(
        !ok,
        "the child's matching tty must decide over first-listed lead: {combined}"
    );
    assert!(combined.contains("list_workers"), "{combined}");
    // Phase B: only mx-lead reports the caller's tty.
    p.clear_pane_ttys();
    p.set_pane_tty("mx-child", "/dev/pts/9872");
    let (ok, out, err) = p.run_pty_env(&["worker", "list"], &env);
    let combined = format!("{out}{err}");
    assert!(ok, "lead's matching tty must now decide: {combined}");
    assert!(combined.contains("child"), "{combined}");
    assert!(combined.contains("lead"), "{combined}");
}

/// CLI-02: an unknown help path is an error on stderr (exit 1), not the
/// general overview at exit 0. The bare prefix keeps the overview.
#[test]
fn unknown_help_path_is_an_error_not_the_overview() {
    let p = Project::new("help-typo");
    // No config: help answers (or refuses) before anything loads.
    let (ok, _, err) = p.run(&["help", "typo"]);
    assert!(!ok, "`mx help typo` must fail");
    assert!(err.contains("unknown help topic `typo`"), "{err}");
    let (ok, _, err) = p.run(&["worker", "typo", "--help"]);
    assert!(!ok, "`mx worker typo --help` must fail");
    assert!(err.contains("unknown help topic"), "{err}");
    let (ok, _, err) = p.run(&["worker", "spwan", "--help"]);
    assert!(!ok);
    assert!(err.contains("did you mean `mx worker spawn`"), "{err}");
    // Bare prefix and known paths still print their page at exit 0.
    let (ok, out, err) = p.run(&["help"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx worker list"), "{out}");
    let (ok, out, err) = p.run(&["help", "worker"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx worker"), "{out}");
}

/// CLI-02: `mx log` refuses positionals, and --json with --path is an
/// explicit conflict instead of --path winning in silence.
#[test]
fn log_positional_and_json_path_conflict_are_refused() {
    let p = Project::new("log-strict");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["log", "extra"]);
    assert!(!ok);
    assert!(err.contains("unexpected argument `extra`"), "{err}");
    let (ok, _, err) = p.run(&["log", "--json", "--path"]);
    assert!(!ok);
    assert!(err.contains("exclusive"), "{err}");
    let (ok, _, err) = p.run(&["history", "extra"]);
    assert!(!ok);
    assert!(err.contains("unexpected argument `extra`"), "{err}");
}

/// Turn on `general.default_approve` in the fixture config: every spawn
/// must then be recorded `pending` instead of launching its harness.
fn enable_default_approve(p: &Project) {
    let config = p.dir.join(".mx/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace(
            "status_hint = false",
            "status_hint = false\ndefault_approve = true",
        ),
    )
    .unwrap();
}

/// The JSON object of one worker in a `worker list --json` line: from its
/// opening brace to the first closing brace (no field before `status`
/// carries one), so a status assertion names exactly that worker.
fn record_segment<'a>(json: &'a str, name: &str) -> &'a str {
    json.split(&format!("{{\"name\":\"{name}\""))
        .nth(1)
        .unwrap_or_else(|| panic!("{name} missing: {json}"))
        .split('}')
        .next()
        .unwrap()
}

/// T3 (--no-approve vector): `general.default_approve = true` promises a
/// human decision before any harness starts. A restricted spawn-only
/// caller holds `spawn_worker` but not approve powers, so its CLI
/// `--no-approve` must be filtered (ignored, with a warning naming it):
/// the spawn still happens, recorded `pending` exactly as the MCP tool
/// would record it. The orchestrator's `--no-approve` keeps its effect.
#[test]
fn no_approve_is_filtered_for_a_spawn_only_caller_under_default_approve() {
    let p = Project::new("policy-no-approve-filter");
    write_config(&p.dir);
    // The spawn-only caller itself starts normally, before the flip.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "boss",
        "--task",
        "x",
        "--mx-tools",
        "spawn_worker",
    ]);
    assert!(ok, "{err}");
    enable_default_approve(&p);

    let env = [("MX_AGENT", "boss")];
    let (ok, out, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "kid",
            "--task",
            "x",
            "--no-approve",
        ],
        &env,
    );
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("pending approval"), "{out}");
    assert!(
        err.contains("--no-approve") && err.contains("restricted"),
        "the filtered flag must be named on stderr: {err}"
    );
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        record_segment(&json, "kid").contains("\"status\":\"pending\""),
        "kid must stay pending despite --no-approve: {json}"
    );
    assert!(!p.fake_sessions().contains("mx-kid"), "{json}");

    // The orchestrator (no resolved worker caller) keeps `--no-approve`.
    let (ok, out, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "free",
        "--task",
        "x",
        "--no-approve",
    ]);
    assert!(ok, "{err}");
    assert!(!out.contains("pending approval"), "{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(
        !record_segment(&json, "free").contains("\"status\":\"pending\""),
        "the orchestrator --no-approve must launch: {json}"
    );
    assert!(p.fake_sessions().contains("mx-free"), "{json}");
}


/// A1-3: extract the stable denial code (`[snake_case]`) a refusal
/// carries, whichever surface printed it. The JSON envelopes around MCP
/// text contain `[` of their own, so match whole bracketed codes.
fn denial_code_in(text: &str) -> &'static str {
    for code in [
        "tool_not_allowed",
        "command_not_in_tool_surface",
        "status_self_only",
        "objective_write_not_allowed",
        "unknown_tool",
        "invalid_args",
    ] {
        if text.contains(&format!("[{code}]")) {
            return code;
        }
    }
    panic!("no denial code in: {text}")
}

/// A1-3 parity: the same policy refusal carries the same machine code
/// and the same server-formulated alternative on the CLI (stderr) and
/// over MCP (tool error text). Three representative refusals: a plain
/// capability denial (`list_workers`), another capability on a write
/// verb (`spawn_worker`), the status denial (`set_worker_status` under
/// `parent-only`, which is now a plain denial with no status redirect),
/// and the `:self`-only status refusal.
#[test]
fn mcp_and_cli_policy_refusals_share_denial_codes() {
    let p = Project::new("policy-denial-parity");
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
    let env = [("MX_AGENT", "child")];

    // `list_workers`: CLI `worker list` and MCP `tools/call list_workers`.
    let (ok, _, cli_err) = p.run_env(&["worker", "list"], &env);
    assert!(!ok, "CLI list must be refused under parent-only");
    assert!(cli_err.contains("mx worker list is not allowed"), "{cli_err}");
    assert!(cli_err.contains("may use: message_parent"), "{cli_err}");
    let mcp_err = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":{}}}\n",
    );
    assert!(mcp_err.contains("not available to this worker"), "{mcp_err}");
    assert_eq!(denial_code_in(&cli_err), "tool_not_allowed", "{cli_err}");
    assert_eq!(denial_code_in(&mcp_err), denial_code_in(&cli_err), "{mcp_err}");
    // The alternative segment is the same sentence on both surfaces.
    assert!(
        cli_err.contains("[tool_not_allowed] allowed: message_parent"),
        "{cli_err}"
    );
    assert!(
        mcp_err.contains("[tool_not_allowed] allowed: message_parent"),
        "{mcp_err}"
    );

    // `spawn_worker`: CLI `worker spawn` and MCP `tools/call spawn_worker`.
    let (ok, _, cli_err) = p.run_env(
        &["worker", "spawn", "--name", "kid", "--task", "y"],
        &env,
    );
    assert!(!ok, "CLI spawn must be refused under parent-only");
    assert!(
        cli_err.contains("needs the `spawn_worker` capability"),
        "{cli_err}"
    );
    let mcp_err = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"kid\",\"task\":\"y\"}}}\n",
    );
    assert_eq!(denial_code_in(&mcp_err), denial_code_in(&cli_err), "{mcp_err}");
    assert_eq!(denial_code_in(&cli_err), "tool_not_allowed", "{cli_err}");

    // `set_worker_status` denied outright: an ordinary capability denial on
    // both surfaces. There is no status-specific redirect any more, so
    // `mx worker status done` is never offered as the way to finish; the
    // completion channel is named by the allowlist alone.
    let (ok, _, cli_err) = p.run_env(&["worker", "status", "child", "done"], &env);
    assert!(!ok, "CLI status write must be refused under parent-only");
    assert!(
        cli_err.contains("needs the `set_worker_status` capability"),
        "{cli_err}"
    );
    assert!(cli_err.contains("mx worker submit-result"), "{cli_err}");
    assert!(!cli_err.contains("mx worker status done"), "{cli_err}");
    let mcp_err = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"child\",\"status\":\"done\"}}}\n",
    );
    assert_eq!(denial_code_in(&mcp_err), denial_code_in(&cli_err), "{mcp_err}");
    assert!(mcp_err.contains("mx worker submit-result"), "{mcp_err}");
    assert!(!mcp_err.contains("mx worker status done"), "{mcp_err}");

    // `set_worker_status:self` on another worker: same code and same
    // correction on both surfaces, and no submit-result redirect.
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "selfish",
        "--task",
        "z",
        "--mx-tools",
        "set_worker_status:self",
    ]);
    assert!(ok, "{err}");
    let self_env = [("MX_AGENT", "selfish")];
    let (ok, _, cli_err) = p.run_env(&["worker", "status", "lead", "done"], &self_env);
    assert!(!ok, "CLI status of another worker must be refused");
    assert!(
        cli_err.contains("does not allow setting another worker's status"),
        "{cli_err}"
    );
    let mcp_err = mcp_call(
        &p,
        &self_env,
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"set_worker_status\",\"arguments\":{\"name\":\"lead\",\"status\":\"done\"}}}\n",
    );
    assert!(mcp_err.contains("\"isError\":true"), "{mcp_err}");
    assert!(
        mcp_err.contains("does not allow setting another worker's status"),
        "{mcp_err}"
    );
    assert_eq!(denial_code_in(&cli_err), "status_self_only", "{cli_err}");
    assert_eq!(denial_code_in(&mcp_err), denial_code_in(&cli_err), "{mcp_err}");
    assert!(
        cli_err.contains("[status_self_only] set only your own worker's status"),
        "{cli_err}"
    );
    assert!(
        mcp_err.contains("[status_self_only] set only your own worker's status"),
        "{mcp_err}"
    );
}

/// A1-3, surface-specific codes: refusals with no counterpart on the
/// other surface still carry their stable code and the corrected next
/// call — CLI-only `command_not_in_tool_surface` and
/// `objective_write_not_allowed`, MCP-only `unknown_tool` and
/// `invalid_args` (both the `-32602` dispatch rejections and the strict
/// unknown-field gate). Historical sentences stay intact as prefixes.
#[test]
fn surface_specific_refusals_carry_their_denial_codes() {
    let p = Project::new("policy-denial-surface");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "shared", "the goal"]);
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
    let env = [("MX_AGENT", "child")];

    // CLI: `restore` is gated behind the `spawn_worker` capability
    // (tool_for_command), so a parent-only caller gets tool_not_allowed
    // naming spawn_worker (pre-existing pin in
    // `restricted_worker_cannot_install_restore_or_probe`).
    let (ok, _, err) = p.run_env(&["restore"], &env);
    assert!(!ok, "restore must be refused for a restricted worker");
    assert!(err.contains("is not allowed"), "{err}");
    assert!(err.contains("may use: message_parent"), "{err}");
    assert_eq!(denial_code_in(&err), "tool_not_allowed", "{err}");
    assert!(
        err.contains("[tool_not_allowed] allowed: message_parent"),
        "{err}"
    );

    // CLI: objective write is orchestrator-only for restricted workers.
    let (ok, _, err) = p.run_env(&["objective", "write", "shared", "moved"], &env);
    assert!(!ok, "a restricted worker rewrote the objective");
    assert!(err.contains("not allowed: mx objective write"), "{err}");
    assert_eq!(denial_code_in(&err), "objective_write_not_allowed", "{err}");

    // MCP dispatch: malformed `tools/call` params keep JSON-RPC -32602
    // and gain `[invalid_args]` plus the valid call shape.
    let refused = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\",\"params\":\"nope\"}\n",
    );
    assert!(refused.contains("\"code\":-32602"), "{refused}");
    assert!(
        refused.contains("invalid params: tools/call requires an object"),
        "{refused}"
    );
    assert_eq!(denial_code_in(&refused), "invalid_args", "{refused}");
    assert!(refused.contains("send `params` as an object"), "{refused}");

    // MCP dispatch: a non-object `arguments` is the same code.
    let refused = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":[1]}}\n",
    );
    assert!(refused.contains("invalid params: arguments must be an object"), "{refused}");
    assert_eq!(denial_code_in(&refused), "invalid_args", "{refused}");

    // MCP strict gate: an undeclared field keeps its historical detail
    // and gains `[invalid_args]` with the corrected retry shape. The
    // unrestricted orchestrator reaches the gate (no policy denial).
    let refused = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":{\"bogus\":1}}}\n",
    );
    assert!(refused.contains("unknown argument `bogus`"), "{refused}");
    assert_eq!(denial_code_in(&refused), "invalid_args", "{refused}");
    assert!(
        refused.contains("retry with only the arguments declared for this tool"),
        "{refused}"
    );

    // MCP dispatch: an unknown tool keeps its error and gains the code.
    let refused = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":12,\"method\":\"tools/call\",\"params\":{\"name\":\"no_such_tool\",\"arguments\":{}}}\n",
    );
    assert!(refused.contains("unknown tool `no_such_tool`"), "{refused}");
    assert_eq!(denial_code_in(&refused), "unknown_tool", "{refused}");
    assert!(
        refused.contains("[unknown_tool] call a tool named in `tools/list`"),
        "{refused}"
    );
}
