use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn mx() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mx"))
}

struct Project {
    dir: PathBuf,
    logs: PathBuf,
    prime_log: PathBuf,
}

impl Project {
    fn new(tag: &str) -> Project {
        let dir = std::env::temp_dir().join(format!(
            "mx-it-{}-{}-{}",
            tag,
            std::process::id(),
            crate::stamp()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        let logs = dir.join("tmux.log");
        let timeline = dir.join("timeline.log");
        let fake = dir.join("tmux");
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "-L" ]; then shift 2; fi
echo "$@" >> {log}
echo "tmux $*" >> {timeline}
case "$1" in
  -V) echo "tmux 3.8"; exit 0 ;;
  has-session) target="${{3#=}}"; grep -qx "$target" {state}; exit $? ;;
  new-session) name=""; prev=""; for a in "$@"; do if [ "$prev" = "-s" ]; then name="$a"; fi; prev="$a"; done; echo "$name" >> {state}; exit 0 ;;
  list-sessions) cat {state} 2>/dev/null; exit 0 ;;
  list-panes) case "$*" in *#{{pane_dead}}*) sed 's/$/	0/' {state} ;; *) exit 0 ;; esac ;;
  capture-pane) printf 'hello from fake pane\n'; exit 0 ;;
  kill-session) name="${{3#=}}"; grep -v "^$name$" {state} > {state}.tmp 2>/dev/null; mv {state}.tmp {state} 2>/dev/null; exit 0 ;;
  *) exit 0 ;;
esac
"#,
            log = shell_quote(&logs.display().to_string()),
            timeline = shell_quote(&timeline.display().to_string()),
            state = shell_quote(&dir.join("sessions").display().to_string()),
        );
        fs::write(&fake, script).unwrap();
        let mut perms = fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake, perms).unwrap();
        Project {
            dir,
            logs,
            prime_log: PathBuf::new(),
        }
    }

    fn run(&self, args: &[&str]) -> (bool, String, String) {
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new(mx())
            .args(args)
            .current_dir(&self.dir)
            .env("PATH", path)
            .env_remove("MX_AGENT")
            .env_remove("MX_PROJECT")
            .env_remove("TMUX")
            // Prime reads only user-level settings. Keep every test inside
            // its temporary project instead of mutating the real ~/.prime.
            .env("PRIME_AGENT_CODING_AGENT_DIR", self.dir.join("prime-agent-dir"))
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(mx());
        command
            .args(args)
            .current_dir(&self.dir)
            .env("PATH", path)
            .env_remove("MX_AGENT")
            .env_remove("MX_PROJECT")
            .env_remove("TMUX");
        command.env("PRIME_AGENT_CODING_AGENT_DIR", self.dir.join("prime-agent-dir"));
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

    fn logged(&self) -> String {
        fs::read_to_string(&self.logs).unwrap_or_default()
    }

    /// Run mx and feed one line to its stdin. The MCP server is line-framed,
    /// so this exercises the real dispatch instead of a stubbed tool call.
    fn run_stdin(&self, args: &[&str], input: &str, envs: &[(&str, &str)]) -> (bool, String, String) {
        use std::io::Write;
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(mx());
        command
            .args(args)
            .current_dir(&self.dir)
            .env("PATH", path)
            .env_remove("MX_AGENT")
            .env_remove("MX_PROJECT")
            .env_remove("TMUX")
            .env("PRIME_AGENT_CODING_AGENT_DIR", self.dir.join("prime-agent-dir"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    /// Install a fake `prime-agent` that records every invocation and serves
    /// the given `sessions --json` / `list --all --json` fixtures. Tests never
    /// reach the user's real daemon.
    fn with_prime(&mut self, sessions: &str, catalog: &str) {
        let sessions_file = self.dir.join("prime-sessions.json");
        let catalog_file = self.dir.join("prime-catalog.json");
        fs::write(&sessions_file, sessions).unwrap();
        fs::write(&catalog_file, catalog).unwrap();
        self.prime_log = self.dir.join("prime.log");
        let timeline = self.dir.join("timeline.log");
        let fake = self.dir.join("prime-agent");
        let script = format!(
            r#"#!/bin/sh
echo "$@" >> {log}
echo "prime $*" >> {timeline}
case "$1" in
  sessions) cat {sessions} ;;
  list) cat {catalog} ;;
  stop)
    if [ -n "$PRIME_STOP_FAIL" ]; then echo "stop refused" >&2; exit 9; fi
    echo "stopped $2" >> {log} ;;
  *) exit 0 ;;
esac
"#,
            log = shell_quote(&self.prime_log.display().to_string()),
            timeline = shell_quote(&timeline.display().to_string()),
            sessions = shell_quote(&sessions_file.display().to_string()),
            catalog = shell_quote(&catalog_file.display().to_string()),
        );
        fs::write(&fake, script).unwrap();
        let mut perms = fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake, perms).unwrap();
    }

    fn prime_logged(&self) -> String {
        fs::read_to_string(&self.prime_log).unwrap_or_default()
    }

    fn timeline(&self) -> String {
        fs::read_to_string(self.dir.join("timeline.log")).unwrap_or_default()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn write_config(dir: &Path) {
    fs::create_dir_all(dir.join(".multiplexeur")).unwrap();
    fs::write(
        dir.join(".multiplexeur/config.toml"),
        r#"
[general]
default_harness = "claude"
session_prefix = "mx-"
status_hint = false

[harnesses.claude]
label = "Claude Code"
command = "echo"
args = ["--fake"]
prompt = "{task}"

[harnesses.codex]
label = "Codex"
command = "echo"
prompt = ""
"#,
    )
    .unwrap();
}

fn write_omp_config(dir: &Path) {
    fs::create_dir_all(dir.join(".multiplexeur")).unwrap();
    fs::write(
        dir.join(".multiplexeur/config.toml"),
        r#"
[general]
default_harness = "omp"
session_prefix = "mx-"
status_hint = false
brief = false

[harnesses.omp]
label = "OMP"
command = "echo"
args = []
prompt = "{task}"
"#,
    )
    .unwrap();
}

fn write_prime_config(dir: &Path) {
    fs::create_dir_all(dir.join(".multiplexeur")).unwrap();
    fs::write(
        dir.join(".multiplexeur/config.toml"),
        r#"
[general]
default_harness = "prime"
session_prefix = "mx-"
status_hint = false
brief = false

[harnesses.prime]
label = "Prime Agent"
command = "prime-agent"
args = []
prompt = "{task}"
brief_args = []
resume_args = ["--resume", "{prime_session_file}"]
"#,
    )
    .unwrap();
}

/// One resident Prime row. `created` is an RFC3339 UTC timestamp.
fn prime_session(id: &str, cwd: &Path, created: &str, activity: &str) -> String {
    format!(
        r#"{{"sessionId":"{id}","sessionFile":"{file}","activeSessionId":"active-{id}","cwd":"{cwd}","lifecycle":"live","activity":"{activity}","isStreaming":false,"attachedClients":0,"created":"{created}","workerPid":123,"firstMessage":"task"}}"#,
        id = id,
        file = cwd.join(format!("{id}.jsonl")).display(),
        cwd = cwd.display(),
        activity = activity,
        created = created,
    )
}

fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // Convert Unix seconds to a UTC civil date, mirroring the parser in mx.
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        year, month, day, hour, minute, second
    )
}
fn respawn_commands(log: &str) -> Vec<String> {
    log.lines()
        .filter(|line| line.starts_with("respawn-pane "))
        .map(str::to_string)
        .collect()
}

/// Feed one JSON-RPC line to `mx mcp` and return its response.
fn mcp_call(p: &Project, envs: &[(&str, &str)], request: &str) -> String {
    use std::io::Write;
    let path = format!(
        "{}:{}",
        p.dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(mx());
    command
        .args(["mcp", "--root", p.dir.to_str().unwrap()])
        .current_dir(&p.dir)
        .env("PATH", path)
        .env_remove("MX_AGENT")
        .env_remove("MX_PROJECT")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(request.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn spawn_records_sandbox_and_tool_policy() {
    let p = Project::new("limits");
    write_config(&p.dir);
    // A sandbox profile whose wrapper is `true`: the launch is recorded, not
    // executed, by the fake tmux.
    let cfg = fs::read_to_string(p.dir.join(".multiplexeur/config.toml")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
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
        "worker", "restart", "audit", "--sandbox", "none", "--mx-tools", "all",
    ]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(!command.contains("true --die-with-parent"), "{command}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"sandbox\":\"\""), "{json}");
    assert!(json.contains("\"mx_tools\":null"), "{json}");
}

#[test]
fn unknown_sandbox_and_tool_name_are_rejected() {
    let p = Project::new("limits-bad");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "a", "--task", "x", "--sandbox", "nope",
    ]);
    assert!(!ok);
    assert!(err.contains("unknown sandbox"), "{err}");
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "b", "--task", "x", "--mx-tools", "bogus",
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
        "worker", "spawn", "--name", "child", "--task", "y", "--mx-tools", "parent-only",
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
        &["worker", "spawn", "--name", "grand", "--task", "z", "--mx-tools", "all"],
        &env,
    );
    assert!(!ok);
    assert!(err.contains("spawn_worker"), "{err}");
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
        &["worker", "spawn", "--name", "grand", "--task", "z", "--mx-tools", "all"],
        &env,
    );
    assert!(!ok);
    assert!(err.contains("widens"), "{err}");
    // A narrower request succeeds and inherits the parent's restriction.
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "grand", "--task", "z"],
        &env,
    );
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
        "worker", "spawn", "--name", "child", "--task", "y", "--mx-tools", "parent-only",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child")];
    let listed = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
    );
    assert!(listed.contains("message_parent"), "{listed}");
    assert!(!listed.contains("spawn_worker"), "{listed}");
    assert!(!listed.contains("list_workers"), "{listed}");
    let refused = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":{}}}\n",
    );
    assert!(refused.contains("not available to this worker"), "{refused}");
    assert!(refused.contains("message_parent"), "{refused}");
}

#[test]
fn init_creates_config_and_orchestrator_notes() {
    let p = Project::new("init");
    let (ok, out, err) = p.run(&["init"]);
    assert!(ok, "{}", err);
    assert!(out.contains("created"));
    assert!(p.dir.join(".multiplexeur/config.toml").exists());
    assert!(p.dir.join(".multiplexeur/ORCHESTRATOR.md").exists());
    let cfg = fs::read_to_string(p.dir.join(".multiplexeur/config.toml")).unwrap();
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

#[test]
fn spawn_list_capture_and_kill() {
    let p = Project::new("lifecycle");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["spawn", "--name", "reviewer", "--task", "check the parser"]);
    assert!(ok, "{err}");
    assert!(out.contains("mx-reviewer"));
    assert!(p.dir.join(".multiplexeur/workers").exists());
    let log = p.logged();
    assert!(log.contains("new-session -d -s mx-reviewer -c"));
    assert!(
        log.contains("set-environment -t =mx-reviewer MX_AGENT reviewer"),
        "log was:\n{log}"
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

#[test]
fn omp_spawn_isolates_sessions_and_restart_resumes() {
    let p = Project::new("omp-restart");
    write_omp_config(&p.dir);
    let original = "carry out the original task";
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alpha", "--task", original]);
    assert!(ok, "{err}");

    let alpha_dir = p.dir.join(".multiplexeur/omp/sessions/mx-alpha");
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
    let beta_dir = p.dir.join(".multiplexeur/omp/sessions/mx-beta");
    assert!(beta_dir.is_dir());
    assert_ne!(alpha_dir, beta_dir);
    let commands = respawn_commands(&p.logged());
    assert!(commands
        .last()
        .unwrap()
        .contains(beta_dir.to_str().unwrap()));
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
        .env(
            "PATH",
            format!("{}:{}", p.dir.display(), std::env::var("PATH").unwrap()),
        )
        .env("MX_AGENT", "lead")
        .env("MX_PROJECT", &p.dir)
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
        .env("MX_AGENT", "envagent")
        .env("MX_PROJECT", &p.dir)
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
    assert!(!p
        .dir
        .join(".multiplexeur/workers")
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
            .env(
                "PATH",
                format!("{}:{}", p.dir.display(), std::env::var("PATH").unwrap()),
            )
            .env("MX_PROJECT", &p.dir)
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
    assert!(!json.is_empty());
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
fn mcp_spawn_records_the_calling_worker_as_parent() {
    let p = Project::new("mcp-tree");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "x"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"spawn_worker\",\"arguments\":{\"name\":\"grand\",\"task\":\"x\"}}}\n"
    );
    let (ok, out, err) = p.run_stdin(
        &["mcp", "--self", "child", "--parent", "lead"],
        request,
        &[],
    );
    assert!(ok, "{err}\n{out}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    let grand = json
        .split("{\"name\":\"grand\"")
        .nth(1)
        .unwrap_or_else(|| panic!("grand missing: {json}"))
        .split('}')
        .next()
        .unwrap();
    assert!(grand.contains("\"parent\":\"child\""), "{grand}");
    assert!(grand.contains("\"depth\":2"), "{grand}");
}

/// Restoring must keep a root worker at the root. Passing its saved empty
/// parent must not fall back to the environment identity of the restorer,
/// which previously turned lead/child into a two-node cycle.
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
fn install_omp_writes_one_discoverable_extension() {
    let p = Project::new("inst-omp");
    write_config(&p.dir);
    let (ok, out, err) = p.run(&["install", "omp"]);
    assert!(ok, "{err}");
    assert!(out.contains("installed"));
    let ext = p.dir.join(".omp/extensions/mx-omp.ts");
    assert!(ext.exists());
    assert!(!p.dir.join(".multiplexeur/omp/mx-omp.ts").exists());
    let text = fs::read_to_string(&ext).unwrap();
    assert!(text.contains("spawn_worker"));
}

#[test]
fn omp_extension_carries_the_brief_and_headless_approvals() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/mx-omp.ts")).unwrap();
    assert!(source.contains("MX_BRIEF"));
    assert!(source.contains("\"killed\""));
    // stderr is diagnostics: merging it into stdout made `worker list --json`
    // unparseable whenever mx warned about a Prime roster.
    assert!(
        source.contains("code === 0 ? stdout.trim()"),
        "runMx must keep stderr out of successful JSON output"
    );
    assert_eq!(source.matches("approval: { tier:").count(), 5);
    for tool in [
        "spawn_worker",
        "message_worker",
        "message_parent",
        "message_children",
        "set_worker_status",
    ] {
        let declaration = source
            .split(&format!("name: \"{}\"", tool))
            .nth(1)
            .unwrap_or_else(|| panic!("{tool} missing"));
        let next = declaration.split("pi.registerTool").next().unwrap();
        assert!(
            next.contains("policy: \"allow\""),
            "{tool} is not approved for headless use"
        );
    }
}

#[test]
fn install_codex_writes_config_once() {
    let p = Project::new("inst-codex");
    write_config(&p.dir);
    let home = p.dir.join("codex-home");
    fs::create_dir_all(&home).unwrap();
    let out = Command::new(mx())
        .args(["install", "codex"])
        .current_dir(&p.dir)
        .env("CODEX_HOME", &home)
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
    let config = fs::read_to_string(home.join("config.toml")).unwrap();
    assert_eq!(config.matches("[mcp_servers.mx]").count(), 1);
    assert!(config.contains("tool_timeout_sec"));
    // The global Codex config is shared by every session on the machine, so the
    // mx entry must not pin a project root: Codex gives the stdio child its own
    // working directory and mx walks up from there. A pinned root sent workers
    // in every other project to this directory's registry.
    assert!(
        !config.contains("--root"),
        "the global mx entry must stay project-agnostic:\n{config}"
    );
    // Re-running must not duplicate the table.
    let out = Command::new(mx())
        .args(["install", "codex"])
        .current_dir(&p.dir)
        .env("CODEX_HOME", &home)
        .env(
            "PATH",
            format!("{}:{}", p.dir.display(), std::env::var("PATH").unwrap()),
        )
        .output()
        .unwrap();
    assert!(out.status.success());
    let config = fs::read_to_string(home.join("config.toml")).unwrap();
    assert_eq!(config.matches("[mcp_servers.mx]").count(), 1);
}

#[test]
fn install_prime_writes_the_agent_dir_not_the_project() {
    let p = Project::new("inst-prime");
    write_config(&p.dir);
    // Prime ignores project-scoped `mcpServers`: the entry must land in the
    // user-level agent directory it actually reads.
    let agent = p.dir.join("prime-agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"groq","mcpServers":{"other":{"type":"stdio","command":"/bin/true","args":[]}}}"#,
    )
    .unwrap();
    let out = Command::new(mx())
        .args(["install", "prime"])
        .current_dir(&p.dir)
        .env("PRIME_AGENT_CODING_AGENT_DIR", &agent)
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
    let settings = fs::read_to_string(agent.join("settings.json")).unwrap();
    assert!(settings.contains("\"mx\""), "{settings}");
    assert!(
        settings.contains("\"defaultProvider\": \"groq\""),
        "{settings}"
    );
    assert!(settings.contains("\"other\""), "{settings}");
    assert_eq!(settings.matches("\"mx\"").count(), 1, "{settings}");
    // Prime's file is user-level and shared by every project, so its entry must
    // not pin a root either; MX_PROJECT carries the project instead.
    assert!(!settings.contains("--root"), "{settings}");
    assert!(!settings.contains("\"cwd\""), "{settings}");
    // The project must stay clean: a project-scoped entry would be ignored.
    assert!(!p.dir.join(".prime/agent/settings.json").exists());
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
    let dir = p.dir.join(".multiplexeur/workers");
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

/// A harness subagent can lose MX_AGENT but keeps MX_WORKER. Reporting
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
fn doctor_fails_when_the_default_harness_is_missing() {
    let p = Project::new("doctor");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        "[general]\ndefault_harness = \"claude\"\n\n[harnesses.claude]\ncommand = \"definitely-not-installed-mx\"\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(!ok);
    assert!(out.contains("missing"), "{out}");
    assert!(err.contains("problem"), "{err}");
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
    std::thread::sleep(std::time::Duration::from_millis(2100));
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
    std::thread::sleep(std::time::Duration::from_millis(2100));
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
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let (_, json, _) = p.run(&["list", "--json"]);
    assert!(json.contains("\"status\":\"running\""), "{json}");

    // With no resident row and no pane, the durable session is simply exited.
    p.with_prime("{\"sessions\":[]}", "{\"sessions\":[]}");
    std::thread::sleep(std::time::Duration::from_millis(2100));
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
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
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
 "#
    )
    .unwrap();
    let created = now_rfc3339();
    let sessions = format!(
        r#"{{"sessions":[{}]}}"#,
        prime_session("alias-1", &p.dir, &created, "idle")
    );
    p.with_prime(&sessions, &sessions);
    let (ok, out, err) = p.run(
        &["worker", "spawn", "--name", "fast", "--harness", "prime-fast", "--task", "x"],
    );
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
    std::thread::sleep(std::time::Duration::from_millis(2100));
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
    let (ok, out, err) = p.run(&["worker", "wait", "w", "--timeout", "8"]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: w"), "{out}");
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
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let (ok, out, err) = p.run(&["list", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"status\":\"running\""), "{out}");
    assert!(
        err.contains("Prime Agent session roster unavailable"),
        "{err}"
    );
}

#[test]
fn doctor_warns_about_an_unattended_codex_misconfiguration() {
    let p = Project::new("doctor-codex");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        // `args = []` is what an older mx wrote: it inherits nothing, so the
        // worker would launch with no approval flag and no --no-alt-screen.
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = []\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "doctor must warn, not fail: {err}");
    assert!(out.contains("no approval flag"), "{out}");
    assert!(out.contains("--no-alt-screen"), "{out}");
}

#[test]
fn doctor_still_warns_for_on_request_approval() {
    let p = Project::new("doctor-codex-ask");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = [\"-a\", \"on-request\", \"--no-alt-screen\"]\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(out.contains("no approval flag"), "{out}");
}

#[test]
fn doctor_accepts_an_unattended_codex_configuration() {
    let p = Project::new("doctor-codex-ok");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        "[general]\ndefault_harness = \"codex\"\n\n[harnesses.codex]\ncommand = \"echo\"\nargs = [\"-a\", \"never\", \"-s\", \"workspace-write\", \"--no-alt-screen\"]\nprompt = \"{task}\"\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["doctor"]);
    assert!(ok, "{err}");
    assert!(!out.contains("no approval flag"), "{out}");
    assert!(!out.contains("no --no-alt-screen"), "{out}");
}

/// Append raw bytes to a worker's outbox, creating `sandbox/<name>/` the way
/// a worker inside its own sandbox would.
fn outbox_append(project: &Project, name: &str, text: &str) {
    use std::io::Write;
    let dir = project.dir.join("sandbox").join(name);
    fs::create_dir_all(&dir).unwrap();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("OUTBOX.jsonl"))
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn spawn_one(p: &Project, name: &str) {
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
    assert!(ok, "{err}");
}

/// The orchestrator reads each complete line exactly once: the first call
/// returns everything appended so far, the second returns nothing.
#[test]
fn inbox_reads_appends_once_and_persists_the_cursor() {
    let p = Project::new("inbox-once");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    outbox_append(&p, "reporter", "{\"kind\":\"note\",\"what\":\"a\"}\n");
    outbox_append(&p, "reporter", "{\"kind\":\"done\"}\n");
    outbox_append(&p, "reporter", "{\"kind\":\"note\",\"what\":\"b\"}\n");

    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 3, "{out}");
    assert!(out.contains("\"name\":\"reporter\""), "{out}");
    assert!(out.contains("\"skipped\":0"), "{out}");
    assert!(out.contains("\"json\":{\"kind\":\"done\"}"), "{out}");
    assert!(out.contains("\"cursor\":\""), "cursor must be encoded: {out}");
    // The cursor file lives beside the worker records.
    let cursors: Vec<_> = fs::read_dir(p.dir.join(".multiplexeur/workers"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".inbox.cursor"))
        .collect();
    assert_eq!(cursors.len(), 1, "{cursors:?}");
    let saved = fs::read_to_string(cursors[0].path()).unwrap();
    assert!(saved.contains("\"byte_offset\""), "{saved}");
    assert!(saved.contains("\"last_line\": 3"), "{saved}");

    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert!(out.contains("\"skipped\":0"), "{out}");
}

/// A line without its newline is a write in progress: it stays invisible and
/// the cursor must not pass it.
#[test]
fn inbox_waits_for_the_newline_before_returning_a_line() {
    let p = Project::new("inbox-partial");
    write_config(&p.dir);
    spawn_one(&p, "writer");
    outbox_append(&p, "writer", "{\"a\":1}");
    let (ok, out, err) = p.run(&["worker", "inbox", "writer", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    outbox_append(&p, "writer", "\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "writer", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(out.contains("\"json\":{\"a\":1}"), "{out}");
}

/// A malformed line is never swallowed: it comes back with `json: null` and
/// bumps `skipped`, and the rest of the read still works.
#[test]
fn inbox_reports_malformed_json_instead_of_failing() {
    let p = Project::new("inbox-badjson");
    write_config(&p.dir);
    spawn_one(&p, "sloppy");
    outbox_append(&p, "sloppy", "not json\n{\"kind\":\"ok\"}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "sloppy", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"skipped\":1"), "{out}");
    assert!(out.contains("\"line\":1,\"json\":null"), "{out}");
    assert!(out.contains("\"line\":2,\"json\":{\"kind\":\"ok\"}"), "{out}");
    // Human output names the problem instead of dropping the line.
    let (ok, out, err) = p.run(&["worker", "inbox", "sloppy"]);
    assert!(ok, "{err}");
    assert!(out.is_empty(), "{out}");
}

/// A worker that never wrote anything is not an error; the JSON cursor is
/// null so a caller can tell "no outbox" from "nothing new".
#[test]
fn inbox_without_an_outbox_succeeds_with_a_null_cursor() {
    let p = Project::new("inbox-absent");
    write_config(&p.dir);
    spawn_one(&p, "quiet");
    let (ok, out, err) = p.run(&["worker", "inbox", "quiet", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"cursor\":null"), "{out}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert!(out.contains("\"skipped\":0"), "{out}");
    // Human output points at the path a worker is expected to write.
    let (ok, out, err) = p.run(&["worker", "inbox", "quiet"]);
    assert!(ok, "{err}");
    assert!(out.contains("no OUTBOX.jsonl yet"), "{out}");
    assert!(out.contains("sandbox/quiet/OUTBOX.jsonl"), "{out}");
}

/// An unknown worker name is a hard error, like every other worker command.
#[test]
fn inbox_rejects_an_unknown_worker() {
    let p = Project::new("inbox-unknown");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "inbox", "nobody"]);
    assert!(!ok);
    assert!(err.contains("unknown worker 'nobody'"), "{err}");
    let (ok, _, err) = p.run(&["worker", "inbox"]);
    assert!(!ok);
    assert!(err.contains("--all"), "{err}");
    // A name combined with --all must not be silently ignored.
    let (ok, _, err) = p.run(&["worker", "inbox", "nobody", "--all"]);
    assert!(!ok);
    assert!(err.contains("not both"), "{err}");
}

/// A replaced file (truncate then append) cannot use the stored offset: mx
/// restarts from zero and says so on stderr.
#[test]
fn inbox_resets_after_truncation_with_a_warning() {
    let p = Project::new("inbox-trunc");
    write_config(&p.dir);
    spawn_one(&p, "cycler");
    outbox_append(
        &p,
        "cycler",
        "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n",
    );
    let (ok, out, err) = p.run(&["worker", "inbox", "cycler", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 3, "{out}");
    fs::write(
        p.dir.join("sandbox/cycler/OUTBOX.jsonl"),
        "{\"fresh\":true}\n",
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "inbox", "cycler", "--json"]);
    assert!(ok, "{err}");
    assert!(err.contains("truncated, cursor reset"), "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(out.contains("\"line\":1,\"json\":{\"fresh\":true}"), "{out}");
}

/// --reset replays the file from the beginning for exactly this call, then
/// stores the resulting position so the next read is silent again.
#[test]
fn inbox_reset_replays_everything() {
    let p = Project::new("inbox-reset");
    write_config(&p.dir);
    spawn_one(&p, "replayer");
    outbox_append(&p, "replayer", "{\"n\":1}\n{\"n\":2}\n");
    let (ok, _, err) = p.run(&["worker", "inbox", "replayer"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "inbox", "replayer", "--reset", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 2, "{out}");
    let (ok, out, err) = p.run(&["worker", "inbox", "replayer", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}

/// --since replays from an explicit cursor without touching the stored one.
#[test]
fn inbox_since_replays_without_moving_the_cursor() {
    let p = Project::new("inbox-since");
    write_config(&p.dir);
    spawn_one(&p, "sourced");
    outbox_append(&p, "sourced", "{\"n\":1}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "sourced", "--json"]);
    assert!(ok, "{err}");
    let cursor = out
        .split("\"cursor\":\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_string();
    outbox_append(&p, "sourced", "{\"n\":2}\n");
    // The zero cursor re-reads the first line as well.
    let zero = "eyJvZmZzZXQiOjAsImxpbmUiOjB9";
    let (ok, out, err) = p.run(&["worker", "inbox", "sourced", "--since", zero, "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 2, "{out}");
    // The stored cursor still points after line 1, and --since moved nothing.
    let saved: Vec<_> = fs::read_dir(p.dir.join(".multiplexeur/workers"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".inbox.cursor"))
        .collect();
    assert_eq!(saved.len(), 1);
    let text = fs::read_to_string(saved[0].path()).unwrap();
    assert!(text.contains("\"last_line\": 1"), "{text}");
    // Re-reading from the cursor the caller just received returns only line 2.
    let (ok, out, err) = p.run(&["worker", "inbox", "sourced", "--since", &cursor, "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(out.contains("\"line\":2"), "{out}");
    // The persisted position is unchanged by both replays.
    let text = fs::read_to_string(saved[0].path()).unwrap();
    assert!(text.contains("\"last_line\": 1"), "{text}");
    // A malformed cursor is rejected.
    let (ok, _, err) = p.run(&["worker", "inbox", "sourced", "--since", "nope"]);
    assert!(!ok);
    assert!(err.contains("base64") || err.contains("invalid"), "{err}");
    let (ok, _, err) = p.run(&[
        "worker", "inbox", "sourced", "--since", "eyJvZmZzZXQiOjAsImxpbmUiOjB9", "--all",
    ]);
    assert!(!ok);
    assert!(err.contains("--all"), "{err}");
}

/// --all returns the workers that actually have an outbox, and skips the rest.
#[test]
fn inbox_all_lists_only_workers_with_an_outbox() {
    let p = Project::new("inbox-all");
    write_config(&p.dir);
    for name in ["alpha", "bravo", "charlie", "delta"] {
        spawn_one(&p, name);
    }
    outbox_append(&p, "alpha", "{\"who\":\"alpha\"}\n");
    outbox_append(&p, "bravo", "{\"who\":\"bravo\"}\n");
    outbox_append(&p, "charlie", "not json\n");
    // delta never wrote anything and must not appear.
    let (ok, out, err) = p.run(&["worker", "inbox", "--all", "--json"]);
    assert!(ok, "{err}");
    assert!(out.starts_with("{\"workers\":{"), "{out}");
    for name in ["alpha", "bravo", "charlie"] {
        assert!(out.contains(&format!("\"{}\":{{", name)), "{}: {out}", name);
    }
    assert!(!out.contains("delta"), "{out}");
    assert!(out.contains("\"skipped\":1"), "{out}");
    // A second pass is silent for every worker.
    let (ok, out, err) = p.run(&["worker", "inbox", "--all", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"lines\":[]").count(), 3, "{out}");
    // Human output prefixes every message with its worker.
    outbox_append(&p, "alpha", "{\"who\":\"alpha\"}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "--all"]);
    assert!(ok, "{err}");
    assert!(out.contains("alpha:2"), "{out}");
}

/// `list --json` announces which workers have an outbox, which is what a
/// script uses to decide whether to read one.
#[test]
fn list_json_reports_has_outbox() {
    let p = Project::new("inbox-list-flag");
    write_config(&p.dir);
    spawn_one(&p, "writer");
    spawn_one(&p, "silent");
    outbox_append(&p, "writer", "{\"a\":1}\n");
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let writer = json.split("\"name\":\"writer\"").nth(1).unwrap();
    assert!(writer.contains("\"has_outbox\":true"), "{json}");
    let silent = json.split("\"name\":\"silent\"").nth(1).unwrap();
    assert!(silent.contains("\"has_outbox\":false"), "{json}");
}

/// A killed worker keeps its record, so a late collection still works — the
/// scenario the cursor exists for.
#[test]
fn inbox_reads_a_killed_worker_and_forget_drops_the_cursor() {
    let p = Project::new("inbox-killed");
    write_config(&p.dir);
    spawn_one(&p, "gone");
    let (ok, _, err) = p.run(&["worker", "kill", "gone"]);
    assert!(ok, "{err}");
    outbox_append(&p, "gone", "{\"kind\":\"done\"}\n");
    let (ok, out, err) = p.run(&["worker", "inbox", "gone", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(p.dir.join(".multiplexeur/workers").exists());
    let cursors = |p: &Project| {
        fs::read_dir(p.dir.join(".multiplexeur/workers"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".inbox.cursor"))
            .count()
    };
    assert_eq!(cursors(&p), 1);
    let (ok, _, err) = p.run(&["worker", "kill", "gone", "--forget"]);
    assert!(ok, "{err}");
    // The record and its cursor are both gone; the outbox file is untouched.
    assert_eq!(cursors(&p), 0);
    assert!(p.dir.join("sandbox/gone/OUTBOX.jsonl").is_file());
    let (ok, _, err) = p.run(&["worker", "inbox", "gone"]);
    assert!(!ok);
    assert!(err.contains("unknown worker"), "{err}");
}
