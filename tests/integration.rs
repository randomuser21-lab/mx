use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn mx() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mx"))
}

/// Remove every variable mx exports into a worker session. A test run from
/// inside an mx worker would otherwise inherit a policy, an identity or a
/// socket and fail for reasons unrelated to the code under test. Keep this
/// in sync with the spawn environment in src/worker.rs.
fn scrub_worker_env(command: &mut Command) {
    for key in [
        "MX_AGENT",
        "MX_AGENT_SESSION",
        "MX_BIN",
        "MX_BRIEF",
        "MX_DEPTH",
        "MX_FEEDBACK_FILE",
        "MX_ORCHESTRATOR",
        "MX_PARENT",
        "MX_PROJECT",
        "MX_TMUX_SOCKET",
        "MX_TOOLS",
        "MX_WORKER",
        "TMUX",
        "TMUX_PANE",
    ] {
        command.env_remove(key);
    }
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
if [ "$1" = "-L" ]; then echo "$2" >> {sockets}; shift 2; fi
echo "$@" >> {log}
echo "tmux $*" >> {timeline}
case "$1" in
  -V) echo "tmux 3.8"; exit 0 ;;
  has-session) if [ -n "$MX_FAKE_TMUX_FAIL" ]; then echo "error connecting to server" >&2; exit 1; fi; target="${{3#=}}"; if grep -qx "$target" {state}; then exit 0; else echo "can't find session: $target" >&2; exit 1; fi ;;
  new-session) name=""; prev=""; for a in "$@"; do if [ "$prev" = "-s" ]; then name="$a"; fi; prev="$a"; done; echo "$name" >> {state}; exit 0 ;;
  list-sessions) cat {state} 2>/dev/null; exit 0 ;;
  list-panes) case "$*" in
    *pane_dead*) target=""; prev=""; for a in "$@"; do if [ "$prev" = "-t" ]; then target="${{a#=}}"; target="${{target%:}}"; fi; prev="$a"; done; if [ -n "$target" ]; then if grep -qx "$target" {state}; then printf '0
'; else printf '1
'; fi; else sed 's/$/\t0/' {state} 2>/dev/null; fi ;;
    *) exit 0 ;;
  esac ;;
  capture-pane) printf 'hello from fake pane\n'; exit 0 ;;
  # No attached client: real tmux answers '#S' with the most recently created
  # session, which is the previous worker from the second spawn on.
  display-message) case "$*" in *#{{session_name}}*) tail -n 1 {state} 2>/dev/null ;; *#S*) tail -n 1 {state} 2>/dev/null ;; esac; exit 0 ;;
  send-keys|paste-buffer) printf '%s %s\n' "$(date +%s%N)" "$*" >> {stamps}; exit 0 ;;
  # The multiline path loads the text into a tmux buffer; record the payload so
  # a test can assert what was typed, not just that a paste happened.
  load-buffer) printf '%s\n' "$(cat)" >> {buffers}; exit 0 ;;
  kill-session) name="${{3#=}}"; grep -v "^$name$" {state} > {state}.tmp 2>/dev/null; mv {state}.tmp {state} 2>/dev/null; exit 0 ;;
  *) exit 0 ;;
esac
"#,
            log = shell_quote(&logs.display().to_string()),
            timeline = shell_quote(&timeline.display().to_string()),
            sockets = shell_quote(&dir.join("sockets").display().to_string()),
            state = shell_quote(&dir.join("sessions").display().to_string()),
            stamps = shell_quote(&dir.join("stamps.log").display().to_string()),
            buffers = shell_quote(&dir.join("buffers.log").display().to_string()),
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
        self.run_env(args, &[])
    }

    fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(mx());
        command.args(args).current_dir(&self.dir).env("PATH", path);
        scrub_worker_env(&mut command);
        command.env(
            "PRIME_AGENT_CODING_AGENT_DIR",
            self.dir.join("prime-agent-dir"),
        );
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

    /// Socket names passed through `tmux -L`; empty entries mean the default
    /// server. Lets tests prove which server a lifecycle command targeted.
    fn socket_log(&self) -> String {
        fs::read_to_string(self.dir.join("sockets")).unwrap_or_default()
    }

    /// Like `run_env`, for the tests that need a custom environment
    /// (`CODEX_HOME`, a fake agent dir) while still scrubbing every MX_*
    /// variable mx would otherwise inherit from the shell running the suite.
    fn run_extra(&self, args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
        use std::process::Command as StdCommand;
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = StdCommand::new(mx());
        command.args(args).current_dir(&self.dir).env("PATH", path);
        scrub_worker_env(&mut command);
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

    /// Run mx and feed one line to its stdin. The MCP server is line-framed,
    /// so this exercises the real dispatch instead of a stubbed tool call.
    fn run_stdin(
        &self,
        args: &[&str],
        input: &str,
        envs: &[(&str, &str)],
    ) -> (bool, String, String) {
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
            .env(
                "PRIME_AGENT_CODING_AGENT_DIR",
                self.dir.join("prime-agent-dir"),
            )
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        scrub_worker_env(&mut command);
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
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    scrub_worker_env(&mut command);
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
    let cfg = fs::read_to_string(p.dir.join(".multiplexeur/config.toml")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!("{cfg}\n[sandboxes.box]\ncommand = \"true\"\nread_only = [\"/\"]\n"),
    )
    .unwrap();
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "audit", "--task", "look", "--sandbox", "box",
    ]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    let status_dir = p.dir.join(".multiplexeur/status");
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
    let record = fs::read_dir(p.dir.join(".multiplexeur/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = p.dir.join(".multiplexeur/status").join(format!("{stem}.status"));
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
        .args(["--root", p.dir.to_str().unwrap(), "worker", "list", "--json"])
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
    // No profiles yet: an empty sweep is not an error.
    let (ok, out, err) = p.run(&["sandbox", "test"]);
    assert!(ok, "{err}");
    assert!(out.contains("[sandboxes.NAME]"), "{out}");
    // An unknown profile is a hard error, not a silent skip.
    let (ok, _, err) = p.run(&["sandbox", "test", "nope"]);
    assert!(!ok);
    assert!(err.contains("unknown sandbox"), "{err}");
    // A profile that resolves but cannot be verified must report a failure.
    let cfg = fs::read_to_string(p.dir.join(".multiplexeur/config.toml")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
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
    assert!(out.contains(".multiplexeur/objectives/<slug>.md"), "{out}");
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
    let log_path = p.dir.join(".multiplexeur/mx.log");
    // A project that has not failed yet has no log; asking is not an error.
    let (ok, out, err) = p.run(&["log"]);
    assert!(ok, "{err}");
    assert!(out.contains("(empty)"), "{out}");
    assert!(!log_path.exists());

    // A command that fails must leave the reason behind, not just on stderr.
    let (ok, _, err) = p.run(&["worker", "capture", "ghost"]);
    assert!(!ok);
    assert!(err.contains("unknown agent"), "{err}");
    let logged = fs::read_to_string(&log_path).unwrap();
    assert!(logged.contains(" error cli "), "{logged}");
    assert!(logged.contains("unknown agent `ghost`"), "{logged}");
    // The reproduction line is in the entry itself: a later session must not
    // have to guess which command wrote it.
    assert!(logged.contains("cmd=worker capture ghost"), "{logged}");
    // Exactly one event per failure: a multi-line error must not forge more.
    assert_eq!(logged.lines().count(), 1, "{logged}");

    let (ok, out, err) = p.run(&["log", "--lines", "5"]);
    assert!(ok, "{err}");
    assert!(out.contains("unknown agent `ghost`"), "{out}");

    let (ok, out, _) = p.run(&["log", "--path"]);
    assert!(ok);
    assert_eq!(out.trim(), log_path.display().to_string());

    let (ok, out, err) = p.run(&["log", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"path\""), "{out}");
    assert!(out.contains("unknown agent"), "{out}");

    // The log is a diagnostic, never a new failure mode: a root without a
    // state directory must not create one just to record an error.
    let bare = Project::new("log-bare");
    let (ok, _, _) = bare.run(&["worker", "capture", "ghost"]);
    assert!(!ok);
    assert!(!bare.dir.join(".multiplexeur").exists());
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

/// A worker record is untrusted display data: an escape sequence in the task
/// must not reach the terminal through any human output path. `list` printed
/// the record verbatim, so a task could hijack the clipboard (OSC 52), plant a
/// hyperlink (OSC 8) or retitle the window (OSC 0).
#[test]
fn list_sanitizes_worker_task_text() {
    let p = Project::new("sanitize");
    write_config(&p.dir);
    let task = "safe\x1b]52;c;cHduZWQ=\x07\x1b]8;;http://evil.example\x07CLICK\x1b]8;;\x07\x1b]0;owned\x07";
    let (ok, out, err) = p.run(&["worker", "spawn", "--name", "evil", "--task", task]);
    assert!(ok, "{err}");
    assert!(
        !out.contains('\x1b') && !out.contains('\x07'),
        "spawn echoed the raw task: {out:?}"
    );

    let (ok, out, err) = p.run(&["worker", "list"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("evil"),
        "the worker must still be listed: {out}"
    );
    assert!(out.contains("safe"), "the visible text survives: {out:?}");
    assert!(
        !out.contains('\x1b') && !out.contains('\x07'),
        "list leaked a terminal escape from the record: {out:?}"
    );

    // `--json` is a machine interface and must stay byte-exact: the escape is
    // still escaped in the JSON text, never dropped from the value.
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("\\u001b"),
        "json must keep the record intact: {out}"
    );
}

/// Encode a string as a JSON string literal, escaping control bytes the way
/// `registry::to_json` does, so a record fixture can carry the OSC and BEL
/// sequences a hostile harness would write.
fn json_lit(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Quote a value for the config parser, which decodes `\n` but not `\uXXXX`
/// (see `config::unescape`): a real newline becomes the two characters `\n` so
/// the parsed value holds a real LF while the file stays one line per entry.
fn toml_escape_lit(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Write a worker record straight to disk. A record written by anything other
/// than mx can hold any bytes in any field, so every string field is a
/// candidate injection point.
#[allow(clippy::too_many_arguments)]
fn write_record(
    dir: &Path,
    file: &str,
    name: &str,
    session: &str,
    harness: &str,
    status: &str,
    task: &str,
    parent: &str,
) {
    fs::create_dir_all(dir.join(".multiplexeur/workers")).unwrap();
    let record = format!(
        "{{\"name\":{},\"harness\":{},\"task\":{},\"dir\":{},\"session\":{},\"created\":1,\"updated\":1,\"status\":{},\"orchestrator\":\"\",\"parent\":{},\"depth\":0,\"socket\":\"\",\"sandbox\":\"\",\"mx_tools\":null}}",
        json_lit(name),
        json_lit(harness),
        json_lit(task),
        json_lit(&dir.display().to_string()),
        json_lit(session),
        json_lit(status),
        json_lit(parent),
    );
    fs::write(dir.join(".multiplexeur/workers").join(file), record).unwrap();
}

fn assert_no_escapes(stream: &str, what: &str) {
    assert!(
        !stream.contains('\x1b'),
        "{what} leaked a raw ESC byte: {stream:?}"
    );
    assert!(
        !stream.contains('\x07'),
        "{what} leaked a raw BEL byte: {stream:?}"
    );
}

/// Every string field of a record — not just `task` — is untrusted display
/// data. This poisons name, session, harness, status and task at once and
/// checks the listing, the capture error and the status line.
#[test]
fn record_fields_are_sanitized_across_human_commands() {
    let p = Project::new("sanitize-fields");
    write_config(&p.dir);
    let evil = "\x1b]0;owned\x07";
    let name = format!("victim{evil}");
    let session = format!("mx-victim{evil}");
    let harness = format!("claude{evil}");
    let status = format!("running{evil}");
    let task = format!("task{evil}");
    write_record(
        &p.dir,
        "victim.json",
        &name,
        &session,
        &harness,
        &status,
        &task,
        "",
    );

    let (ok, out, err) = p.run(&["worker", "list"]);
    assert!(ok, "{err}");
    assert_no_escapes(&out, "list stdout");
    assert_no_escapes(&err, "list stderr");
    assert!(out.contains("claude"), "harness is still visible: {out:?}");

    // The `--json` branch stays byte-exact: the record value survives, escaped.
    let (ok, out, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\\u001b"), "json keeps the value: {out}");
    assert_no_escapes(&err, "list --json stderr");

    // capture with no live session builds the error from the poisoned name.
    let (ok, out, err) = p.run(&["worker", "capture", &name]);
    assert!(!ok);
    assert_no_escapes(&err, "capture stderr");
    assert_no_escapes(&out, "capture stdout");

    // status echoes the record's name after writing it.
    let (ok, out, err) = p.run(&["worker", "status", &name, "running"]);
    assert!(ok, "{err}");
    assert_no_escapes(&out, "status stdout");
    assert_no_escapes(&err, "status stderr");
}

/// `mx worker children` prints the child's name, status and session from the
/// record. Turn the harness's own stderr and stdout into a proof that none of
/// the three can carry a terminal escape.
#[test]
fn children_sanitize_record_fields() {
    let p = Project::new("sanitize-children");
    write_config(&p.dir);
    let evil = "\x1b]52;c;cHduZWQ=\x07";
    let child_name = format!("child{evil}");
    let child_session = format!("mx-child{evil}");
    let child_status = format!("waiting{evil}");
    write_record(
        &p.dir,
        "boss.json",
        "boss",
        "mx-boss",
        "claude",
        "running",
        "x",
        "",
    );
    write_record(
        &p.dir,
        "child.json",
        &child_name,
        &child_session,
        "claude",
        &child_status,
        "x",
        "boss",
    );
    // Keep the session present so refresh_statuses does not rewrite the
    // poisoned status to the clean `exited`.
    fs::write(
        p.dir.join("sessions"),
        format!("{child_session}\n"),
    )
    .unwrap();

    let (ok, out, err) = p.run_env(&["worker", "children"], &[("MX_AGENT", "boss")]);
    assert!(ok, "{err}");
    assert!(out.contains("child"), "the child is still listed: {out:?}");
    assert_no_escapes(&out, "children stdout");
    assert_no_escapes(&err, "children stderr");
}

/// The inbox reads a worker name from the record and outbox lines from a file
/// the worker writes from inside its sandbox: both are printed on a human
/// path, both must be sanitized, and both must survive escaped in `--json`.
#[test]
fn inbox_sanitizes_name_and_outbox_lines() {
    let p = Project::new("sanitize-inbox");
    write_config(&p.dir);
    let evil = "\x1b]0;owned\x07";
    let name = format!("reporter{evil}");
    write_record(
        &p.dir,
        "reporter.json",
        &name,
        "mx-reporter",
        "claude",
        "running",
        "x",
        "",
    );

    // No outbox yet: the "no OUTBOX.jsonl yet" line names the worker.
    let (ok, out, err) = p.run(&["worker", "inbox", &name]);
    assert!(ok, "{err}");
    assert!(out.contains("no OUTBOX.jsonl"), "{out:?}");
    assert_no_escapes(&out, "inbox (absent) stdout");
    assert_no_escapes(&err, "inbox (absent) stderr");

    // Now write an outbox with one valid line whose value carries an escape
    // and one malformed line whose raw text carries one.
    let outbox = p
        .dir
        .join("sandbox")
        .join(&name)
        .join("OUTBOX.jsonl");
    fs::create_dir_all(outbox.parent().unwrap()).unwrap();
    fs::write(
        &outbox,
        format!(
            "{}\n{}\n",
            format!(
                "{{\"kind\":\"note\",\"text\":{}}}",
                json_lit(&format!("hello{evil}world"))
            ),
            format!("oops{evil}}}"),
        ),
    )
    .unwrap();

    let (ok, out, err) = p.run(&["worker", "inbox", "--reset", &name]);
    assert!(ok, "{err}");
    assert!(out.contains("reporter"), "the name is still shown: {out:?}");
    assert_no_escapes(&out, "inbox stdout");
    assert_no_escapes(&err, "inbox stderr");

    // `--all` takes the same path with a different caller.
    let (ok, out, err) = p.run(&["worker", "inbox", "--all", "--reset"]);
    assert!(ok, "{err}");
    assert_no_escapes(&out, "inbox --all stdout");
    assert_no_escapes(&err, "inbox --all stderr");

    // The machine interface keeps the value, escaped.
    let (ok, out, err) = p.run(&["worker", "inbox", "--reset", "--json", &name]);
    assert!(ok, "{err}");
    assert!(out.contains("\\u001b"), "json keeps the value: {out}");
    assert_no_escapes(&out, "inbox --json stdout");
}

/// Config values are untrusted too: a harness label or command with an escape
/// must not reach the terminal through `mx config` or `mx doctor`.
#[test]
fn config_labels_and_commands_are_sanitized() {
    let p = Project::new("sanitize-config");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    // Put the raw control bytes in the file: the config reader preserves them
    // verbatim inside a quoted value.
    let evil = "\x1b]0;owned\x07";
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            r#"
[general]
default_harness = "evil"
status_hint = false

[harnesses.evil]
label = "Evil{evil}"
command = "no-such-binary{evil}"
args = ["--fake"]
prompt = "{{task}}"

[sandboxes.evil]
command = "no-such-sandbox{evil}"
"#
        ),
    )
    .unwrap();

    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "{err}");
    // Prove the poisoned values were actually rendered (and not skipped):
    // the label and the command both come from the config file.
    assert!(out.contains("Evil"), "config renders the label: {out:?}");
    assert!(out.contains("no-such-binary"), "config renders the command: {out:?}");
    assert_no_escapes(&out, "config stdout");
    assert_no_escapes(&err, "config stderr");

    let (ok, out, err) = p.run(&["doctor"]);
    // `doctor` may exit non-zero for the missing binary; the text is the point.
    // The absent commands force the branches that print the config value, so
    // assert they ran before asserting the escapes are gone.
    let _ = ok;
    assert!(out.contains("evil"), "doctor renders the harness: {out:?}");
    assert!(
        out.contains("no-such-binary"),
        "doctor renders the missing command: {out:?}"
    );
    assert_no_escapes(&out, "doctor stdout");
    assert_no_escapes(&err, "doctor stderr");
}

/// The global error sink keeps newlines so a usage error can show a blank line
/// before its help paragraph. That made every record-derived value a way to
/// forge a second line: a name containing `\n` printed `mx: FORGED LINE` as if
/// mx itself had written it. Sanitizing the interpolation sites keeps the sink
/// intact while making one error exactly one line.
#[test]
fn record_newlines_cannot_forge_a_second_stderr_line() {
    let p = Project::new("sanitize-newline");
    write_config(&p.dir);
    let forged = "mx: FORGED LINE";
    let name = format!("victim\n{forged}");
    write_record(
        &p.dir,
        "victim.json",
        &name,
        "mx-victim",
        "claude",
        "running",
        "x",
        "",
    );

    // `capture` with an unknown name prints the record list as a hint, so the
    // poisoned name reaches stderr through `find_agent`.
    let (ok, out, err) = p.run(&["worker", "capture", "not-a-worker"]);
    assert!(!ok);
    assert_no_escapes(&err, "capture stderr");
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 1, "one error is one line: {err:?}");
    assert!(
        !err.lines().any(|l| l.starts_with(forged)),
        "the record forged an mx line: {err:?}"
    );
    assert!(err.contains("victim"), "the hint still names it: {err:?}");
    assert_no_escapes(&out, "capture stdout");

    // The same value through a config key: `mx config` reads a poisoned
    // harness label, and a config error reaches the same sink.
    let evil = format!("Evil\n{forged}");
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            "[general]\ndefault_harness = \"evil\"\nstatus_hint = false\n\n[harnesses.evil]\nlabel = {}\ncommand = \"echo\"\nargs = [\"--fake\"]\nprompt = \"{{task}}\"\n",
            json_lit(&evil)
        ),
    )
    .unwrap();
    let (ok, out, err) = p.run(&["config"]);
    assert!(ok, "{err}");
    assert!(out.contains("FORGED") || out.contains("Evil"), "rendered: {out:?}");
    for line in err.lines() {
        assert!(
            !line.starts_with(forged),
            "the config forged an mx line: {err:?}"
        );
    }
    assert_no_escapes(&out, "config stdout");
    assert_no_escapes(&err, "config stderr");
}

/// The config file is the other half of the newline-forgery class: `normalize`
/// and the parser interpolate raw string values into errors that reach the
/// sink, which keeps newlines. A `session_prefix`, a `return_key` or a harness
/// table key split with `\n` used to print `mx: FORGED LINE` as if mx wrote it.
#[test]
fn config_newlines_cannot_forge_a_second_stderr_line() {
    let forged = "mx: FORGED LINE";

    // (a) a session_prefix the validator rejects.
    let p = Project::new("sanitize-config-newline");
    fs::create_dir_all(p.dir.join(".multiplexeur")).unwrap();
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            "[general]\ndefault_harness = \"claude\"\nsession_prefix = {}\nstatus_hint = false\n[harnesses.claude]\ncommand = \"echo\"\nargs = []\nprompt = \"{{task}}\"\n",
            toml_escape_lit(&format!("mx-
{forged}
"))
        ),
    )
    .unwrap();
    for cmd in [
        vec!["worker", "list"],
        vec!["worker", "list", "--json"],
        vec!["config"],
    ] {
        let (ok, out, err) = p.run(&cmd);
        assert!(!ok, "{cmd:?} must fail on the bad prefix");
        assert_eq!(err.lines().count(), 1, "{cmd:?} one error is one line: {err:?}");
        assert!(
            !err.lines().any(|l| l.starts_with(forged)),
            "{cmd:?} forged an mx line: {err:?}"
        );
        assert_no_escapes(&out, "stdout");
        assert_no_escapes(&err, "stderr");
    }

    // (b) a return_key the validator rejects.
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            "[general]\ndefault_harness = \"claude\"\nreturn_key = {}\nstatus_hint = false\n[harnesses.claude]\ncommand = \"echo\"\nargs = []\nprompt = \"{{task}}\"\n",
            toml_escape_lit(&format!("x
{forged}
"))
        ),
    )
    .unwrap();
    let (ok, _out, err) = p.run(&["worker", "list"]);
    assert!(!ok);
    assert_eq!(err.lines().count(), 1, "return_key forged a line: {err:?}");
    assert!(!err.lines().any(|l| l.starts_with(forged)), "{err:?}");

    // (c) a poisoned harness table key, reported through the `available:` list.
    fs::write(
        p.dir.join(".multiplexeur/config.toml"),
        format!(
            "[general]\ndefault_harness = \"nope\"\nstatus_hint = false\n[harnesses.{}]\ncommand = \"echo\"\nargs = []\nprompt = \"{{task}}\"\n",
            toml_escape_lit(&format!("ev
{forged}
il"))
        ),
    )
    .unwrap();
    let (ok, _out, err) = p.run(&["worker", "list"]);
    assert!(!ok);
    assert_eq!(err.lines().count(), 1, "table key forged a line: {err:?}");
    assert!(!err.lines().any(|l| l.starts_with(forged)), "{err:?}");
    assert!(
        err.contains("default_harness"),
        "the diagnostic survives: {err:?}"
    );
}

/// The last members of the newline/escape class are the ones that arrive
/// through argv or through the project path itself: `worker submit-result`
/// interpolated the raw NAME into `unknown worker ...`, and `config`/`doctor`
/// printed the `--root` path verbatim, so a directory called `we<ESC>red`
/// repainted the terminal. Both reach the same `keep_newlines=true` sink.
#[test]
fn argv_and_root_paths_cannot_forge_or_leak() {
    let forged = "mx: FORGED LINE";
    let p = Project::new("sanitize-argv-root");
    write_config(&p.dir);

    // (a) An argv token carrying a newline must not add a second stderr line.
    let ghost = format!("ghost\n{forged}");
    let (ok, out, err) = p.run(&["worker", "submit-result", "--summary", "hi", &ghost]);
    assert!(!ok);
    assert_eq!(err.lines().count(), 1, "argv forged a line: {err:?}");
    assert!(
        !err.lines().any(|l| l.starts_with(forged)),
        "the argv token forged an mx line: {err:?}"
    );
    assert_no_escapes(&out, "submit-result stdout");
    assert_no_escapes(&err, "submit-result stderr");

    // And an argv token carrying a raw escape must not reach the terminal.
    let evil_arg = format!("ghost\x1b]0;owned\x07");
    let (_ok, out, err) = p.run(&["worker", "kill", &evil_arg]);
    assert_no_escapes(&out, "kill stdout");
    assert_no_escapes(&err, "kill stderr");

    // (c) Four more argv members of the same class, each reaching the sink
    // through a different message: an extra `mx install` argument, a bad
    // `--depth`, a `spawn-team` spec path and an unknown harness name. The
    // usage blocks are static and may span lines; what must never happen is a
    // line starting with the forged marker, or more than one `mx:` line.
    // Each case also names the error it expects, so the test cannot pass on a
    // build that refuses the command for an unrelated reason.
    for (args, expected, rendered) in [
        (
            vec!["install", "claude", &ghost],
            "unexpected argument",
            "ghost mx: FORGED LINE",
        ),
        (
            vec!["worker", "children", "--depth", &ghost],
            "invalid depth",
            "ghost mx: FORGED LINE",
        ),
        (
            vec!["worker", "spawn-team", &ghost],
            "cannot read",
            "ghost mx: FORGED LINE",
        ),
        (
            vec!["install", &ghost],
            "is not supported yet",
            // cmd_install lowercases the harness name before printing it.
            "ghost mx: forged line",
        ),
    ] {
        let (ok, out, err) = p.run(&args);
        assert!(!ok, "{args:?} must fail");
        assert!(
            err.contains(expected),
            "{args:?} must report `{expected}`: {err:?}"
        );
        assert!(
            err.contains(rendered),
            "{args:?} must still render the argument: {err:?}"
        );
        assert_no_escapes(&out, "argv stdout");
        assert_no_escapes(&err, "argv stderr");
        assert!(
            !err.lines().any(|l| l.starts_with(forged)),
            "{args:?} forged an mx line: {err:?}"
        );
        let mx_lines = err.lines().filter(|l| l.starts_with("mx: ")).count();
        assert_eq!(mx_lines, 1, "{args:?} must report exactly once: {err:?}");
    }

    // (d) The `--mx-tools` spec is argv text that reaches the policy parser,
    // whose two error messages name the offending tool.
    for poison in [format!("a\n{forged}"), format!("a\x1b]0;owned\x07")] {
        let (ok, out, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            "q",
            "--harness",
            "claude",
            "--mx-tools",
            &poison,
            "--task",
            "t",
        ]);
        assert!(!ok, "the policy must refuse {poison:?}");
        assert!(
            err.contains("unknown mx tool"),
            "the policy error must name the tool: {err:?}"
        );
        assert!(
            err.contains("known: spawn_worker"),
            "the policy error must keep the known-tool list: {err:?}"
        );
        assert_no_escapes(&out, "mx-tools stdout");
        assert_no_escapes(&err, "mx-tools stderr");
        assert!(
            !err.lines().any(|l| l.starts_with(forged)),
            "an mx-tools spec forged an mx line: {err:?}"
        );
        assert_eq!(
            err.lines().filter(|l| l.starts_with("mx: ")).count(),
            1,
            "an mx-tools spec must report once: {err:?}"
        );
        // The argument is still shown, so the user can see what was refused.
        assert!(err.contains("`a"), "the tool is still named: {err:?}");
    }

    // (e) Prime's settings file is parsed straight into an error message, and
    // the JSON parser names the offending character. `mx install prime` reads
    // `$PRIME_AGENT_CODING_AGENT_DIR/settings.json`, which `run_env` points
    // inside the project. The body below makes the parser fail mid-`\u`
    // escape, so the raw message carried three real newlines.
    let agent_dir = p.dir.join("prime-agent-dir");
    fs::create_dir_all(&agent_dir).unwrap();
    fs::write(
        agent_dir.join("settings.json"),
        format!("{{\"mcpServers\": \"\\u0\n\n\nx\"}}"),
    )
    .unwrap();
    let (ok, out, err) = p.run(&["install", "prime"]);
    assert!(!ok, "the poisoned settings must fail the install: {err:?}");
    assert!(
        err.contains("invalid unicode escape"),
        "the settings parse error must be reported: {err:?}"
    );
    assert_no_escapes(&out, "settings stdout");
    assert_no_escapes(&err, "settings stderr");
    assert_eq!(
        err.lines().count(),
        1,
        "a settings parse error must be one line: {err:?}"
    );
    assert_eq!(
        err.lines().filter(|l| l.starts_with("mx: ")).count(),
        1,
        "a settings parse error must be one line: {err:?}"
    );
    assert!(
        !err.lines().any(|l| l.starts_with(forged)),
        "a settings parse error forged an mx line: {err:?}"
    );
    let _ = fs::remove_file(agent_dir.join("settings.json"));

    // (b) A project directory whose NAME carries an escape or a newline. The
    // path is display data wherever it is printed; mx's own resolution keeps
    // the raw value for filesystem work.
    for poison in ["\x1b]0;owned\x07".to_string(), format!("\n{forged}")] {
        let root = p.dir.join(format!("we{poison}red"));
        fs::create_dir_all(root.join(".multiplexeur")).unwrap();
        fs::write(
            root.join(".multiplexeur/config.toml"),
            "[general]\ndefault_harness = \"claude\"\nstatus_hint = false\n[harnesses.claude]\ncommand = \"echo\"\nargs = []\nprompt = \"{task}\"\n",
        )
        .unwrap();
        let root_arg = root.display().to_string();
        for cmd in [
            vec!["--root", root_arg.as_str(), "config"],
            vec!["--root", root_arg.as_str(), "doctor"],
            vec!["--root", root_arg.as_str(), "worker", "list"],
        ] {
            let (_ok, out, err) = p.run(&cmd);
            assert_no_escapes(&out, "root-path stdout");
            assert_no_escapes(&err, "root-path stderr");
            assert!(
                !err.lines().any(|l| l.starts_with(forged)),
                "the root path forged an mx line: {err:?}"
            );
        }
        // A poisoned path also reaches the io error messages of the registry
        // and of the MCP wiring, which used to interpolate the raw Path.
        // `workers` as a regular file forces `cannot read <path>`.
        let bad = root.join(".multiplexeur/workers");
        let _ = fs::remove_dir_all(&bad);
        fs::write(&bad, "").unwrap();
        for cmd in [
            vec!["--root", root_arg.as_str(), "worker", "list"],
            vec!["--root", root_arg.as_str(), "worker", "list", "--json"],
            vec!["--root", root_arg.as_str(), "worker", "inbox", "ghost"],
        ] {
            let (_ok, out, err) = p.run(&cmd);
            assert_no_escapes(&out, "registry-error stdout");
            assert_no_escapes(&err, "registry-error stderr");
            assert!(
                !err.lines().any(|l| l.starts_with(forged)),
                "an io error path forged an mx line: {err:?}"
            );
        }
        let _ = fs::remove_file(&bad);
        fs::create_dir_all(&bad).unwrap();

        // The path is still rendered — sanitizing must not blank it.
        let (_ok, out, _err) = p.run(&["--root", root_arg.as_str(), "config"]);
        assert!(out.contains("project root"), "the path is still shown: {out:?}");
        assert!(
            out.contains("we") && out.contains("red"),
            "the path is still readable: {out:?}"
        );
    }
}

/// Without an attached client, `tmux display-message -p '#S'` answers with the
/// most recently created session. Orchestrator resolution used that answer
/// verbatim, so the second worker of a project became the child of the first:
/// a live probe recorded p2b with orchestrator "mx-p2a". Only a session mx
/// does not manage may answer for the orchestrator.
#[test]
fn spawn_never_records_a_worker_as_orchestrator() {
    let p = Project::new("orchestrator");
    write_config(&p.dir);
    // The user's own session, which mx does not manage.
    fs::write(p.dir.join("sessions"), "work\n").unwrap();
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
            .map(|l| l.to_string())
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
    assert!(log.contains("send-keys -t =mx-lead: -l -- ping"), "{log}");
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
        .env_remove("MX_TOOLS")
        .env_remove("MX_PARENT")
        .env_remove("MX_TMUX_SOCKET")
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
        .env_remove("MX_TOOLS")
        .env_remove("MX_PARENT")
        .env_remove("MX_TMUX_SOCKET")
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
            .env_remove("MX_TOOLS")
            .env_remove("MX_TMUX_SOCKET")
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

/// A worker must not keep loading an extension generated by an older mx: it
/// would advertise the old tool schema (no sandbox, no mx_tools) forever.
#[test]
fn spawn_refreshes_a_stale_omp_extension() {
    let p = Project::new("omp-stale");
    write_omp_config(&p.dir);
    let ext = p.dir.join(".omp/extensions/mx-omp.ts");
    fs::create_dir_all(ext.parent().unwrap()).unwrap();
    fs::write(&ext, "// generated by an older mx\nconst stale = 1;\n").unwrap();
    // The spawn reaches tmux through the fake binary; it is recorded, not run.
    let _ = p.run(&["worker", "spawn", "--name", "fresh", "--task", "x"]);
    let text = fs::read_to_string(&ext).unwrap();
    assert!(text.contains("mx-extension-schema"), "{text}");
    assert!(
        text.contains("mx_tools"),
        "the refreshed extension lacks mx_tools"
    );
    assert!(!text.contains("const stale = 1"), "{text}");
    // A second spawn over the current copy is stable: no duplicate header.
    let _ = p.run(&["worker", "spawn", "--name", "fresh2", "--task", "x"]);
    let again = fs::read_to_string(&ext).unwrap();
    assert_eq!(again.matches("mx-extension-schema").count(), 1, "{again}");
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
    // `message_objective` adds a seventh approved tool: every registered
    // tool must carry an explicit headless approval.
    assert_eq!(source.matches("approval: { tier:").count(), 8);
    // The prompt must list what this session registered. A hand-written
    // inventory here named tools the worker's policy refuses (and would drift
    // from `TOOL_NAMES` the moment one is added).
    assert!(
        source.contains("registered.join(\", \")"),
        "the before_agent_start note must list the tools this session registered"
    );
    assert!(
        !source.contains("message_children, set_worker_status\""),
        "the extension must not carry its own tool inventory"
    );
    for tool in [
        "spawn_worker",
        "spawn_team",
        "message_worker",
        "message_parent",
        "message_children",
        "message_objective",
        "set_worker_status",
        "report_feedback",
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
    let (ok, _, err) = p.run_extra(
        &["install", "codex"],
        &[("CODEX_HOME", home.to_str().unwrap())],
    );
    assert!(ok, "{err}");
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
    let (ok, _, err) = p.run_extra(
        &["install", "codex"],
        &[("CODEX_HOME", home.to_str().unwrap())],
    );
    assert!(ok, "{err}");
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
    let (ok, _, err) = p.run_extra(
        &["install", "prime"],
        &[("PRIME_AGENT_CODING_AGENT_DIR", agent.to_str().unwrap())],
    );
    assert!(ok, "{err}");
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

/// The flag used to be read as the worker name, so `kill --forget NAME`
/// removed nothing while still printing success.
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
        !p.dir
            .join(".multiplexeur/workers")
            .read_dir()
            .unwrap()
            .any(|e| e
                .ok()
                .and_then(|e| e.file_name().to_str().map(|s| s.starts_with("ghost")))
                .unwrap_or(false)),
        "the record file survived"
    );
}

/// The legacy spellings used to dispatch straight to cmd_list/cmd_kill, so a
/// restricted worker could read and kill through them.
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

/// Silently reporting nothing pending hid a typo for the whole timeout.
#[test]
fn wait_rejects_an_unknown_worker_name() {
    let p = Project::new("wait-unknown");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "known", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "wait", "typo", "--timeout", "1"]);
    assert!(!ok);
    assert!(err.contains("unknown worker"), "{err}");
}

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
    assert_eq!(json.matches("mx-agent-").count(), 2, "{json}");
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
    // A worker spawned while the wait is running is accepted.
    let dir = p.dir.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(600));
        let state = std::fs::read_to_string(dir.join("sessions")).unwrap_or_default();
        std::fs::write(dir.join("sessions"), format!("{state}mx-late\n")).unwrap();
        let mut record = dir.join(".multiplexeur/workers/late-0000000000000000.json");
        if let Ok(entries) = dir.join(".multiplexeur/workers").read_dir() {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with("late") {
                    record = entry.path();
                }
            }
        }
        std::fs::write(
            &record,
            r#"{"name":"late","harness":"claude","task":"x","dir":"/tmp","session":"mx-late","created":1,"updated":1,"status":"waiting","orchestrator":"","parent":"","depth":0,"socket":"","sandbox":"","mx_tools":null}"#,
        )
        .unwrap();
    });
    let (ok, out, err) = p.run(&["worker", "wait", "late", "--timeout", "20"]);
    handle.join().unwrap();
    assert!(ok, "{err}");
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
    assert!(
        out.contains("\"cursor\":\""),
        "cursor must be encoded: {out}"
    );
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
    assert!(
        out.contains("\"line\":2,\"json\":{\"kind\":\"ok\"}"),
        "{out}"
    );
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
    outbox_append(&p, "cycler", "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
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
    assert!(
        out.contains("\"line\":1,\"json\":{\"fresh\":true}"),
        "{out}"
    );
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
        "worker",
        "inbox",
        "sourced",
        "--since",
        "eyJvZmZzZXQiOjAsImxpbmUiOjB9",
        "--all",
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

/// The native extensions read their own children through a dedicated verb, so
/// a message_children-only policy does not need list_workers.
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
    let (ok, _, err) = p.run_env(&["worker", "children"], &[("MX_AGENT", "child")]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "restricted",
            "--task",
            "w",
            "--mx-tools",
            "message_parent",
        ],
        &lead,
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(&["worker", "children"], &[("MX_AGENT", "restricted")]);
    assert!(!ok);
    assert!(err.contains("message_children"), "{err}");
}

/// An empty allowlist must survive serialization, the env channel and a
/// restart: the record keeps `[]` and the CLI gate denies every tool.
#[test]
fn mx_tools_none_is_an_explicit_empty_policy() {
    let p = Project::new("policy-none");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "quiet",
        "--task",
        "x",
        "--mx-tools",
        "none",
    ]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"mx_tools\":[]"), "{json}");
    assert!(p.logged().contains("MX_TOOLS none"), "{}", p.logged());

    let env = [("MX_AGENT", "quiet")];
    let (ok, _, err) = p.run_env(&["worker", "list"], &env);
    assert!(!ok);
    assert!(err.contains("restricted to: none"), "{err}");

    let (ok, _, err) = p.run(&["worker", "restart", "quiet"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"mx_tools\":[]"), "{json}");
}

/// The launch wiring must pin the tmux socket for Claude (inside its generated
/// MCP file) and Codex (inline in `-c`), so a non-default `--socket` works.
#[test]
fn mcp_wiring_pins_the_worker_tmux_socket() {
    let p = Project::new("mcp-socket");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "sock", "--task", "x"]);
    assert!(ok, "{err}");
    let mcp_dir = p.dir.join(".multiplexeur/mcp");
    let file = fs::read_dir(&mcp_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .expect("claude mcp config");
    let text = fs::read_to_string(file).unwrap();
    assert!(text.contains("\"--socket\""), "{text}");

    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "sock-codex",
        "--harness",
        "codex",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let log = p.logged();
    assert!(
        log.contains("--socket"),
        "codex wiring lacks the socket:\n{log}"
    );
}

/// Lifecycle verbs must follow the socket stored on the worker, not the socket
/// the current command resolved. A pre-migration record has an empty socket
/// (the shared default server); a test record uses `legacy`.
#[test]
fn lifecycle_commands_target_the_recorded_socket() {
    let p = Project::new("record-socket");
    write_config(&p.dir);
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "old", "--task", "x"],
        &[("MX_TMUX_SOCKET", "legacy")],
    );
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"socket\":\"legacy\""), "{json}");

    fs::write(p.dir.join("sockets"), "").unwrap();
    let (ok, _, err) = p.run(&["worker", "restart", "old"]);
    assert!(ok, "{err}");
    let sockets = p.socket_log();
    assert!(!sockets.trim().is_empty(), "restart never called tmux");
    assert!(
        sockets.lines().all(|s| s == "legacy"),
        "restart used the wrong socket: {sockets}"
    );

    fs::write(p.dir.join("sockets"), "").unwrap();
    let (ok, _, err) = p.run(&["worker", "kill", "old"]);
    assert!(ok, "{err}");
    let sockets = p.socket_log();
    assert!(!sockets.trim().is_empty(), "kill never called tmux");
    assert!(
        sockets.lines().all(|s| s == "legacy"),
        "kill used the wrong socket: {sockets}"
    );
}

/// A tmux transport failure is not proof that the session is gone. Marking the
/// record killed made the lie permanent because refresh preserves `killed`.
#[test]
fn kill_reports_a_tmux_failure_instead_of_marking_the_worker_killed() {
    let p = Project::new("kill-tmux-fail");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alive", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(&["worker", "kill", "alive"], &[("MX_FAKE_TMUX_FAIL", "1")]);
    assert!(!ok, "kill hid the tmux failure");
    assert!(err.contains("cannot check tmux session"), "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"status\":\"running\""), "{json}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(sessions.contains("mx-alive"), "{sessions}");
}

/// A restart whose new sandbox does not exist must fail before stopping the
/// running harness, and it must not write the bad profile into the record.
#[test]
fn failed_restart_validates_before_stopping_and_keeps_the_record() {
    let p = Project::new("restart-validate");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "keep", "--task", "x"]);
    assert!(ok, "{err}");
    let before = p.logged();
    let (ok, _, err) = p.run(&["worker", "restart", "keep", "--sandbox", "typo"]);
    assert!(!ok);
    assert!(err.contains("unknown sandbox"), "{err}");
    assert_eq!(before, p.logged(), "a failed restart touched tmux");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"name\":\"keep\""), "{json}");
    assert!(!json.contains("typo"), "{json}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(sessions.contains("mx-keep"), "{sessions}");
}

#[test]
fn restore_skips_a_paused_worker() {
    let p = Project::new("restore-paused");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "pausedw", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "status", "pausedw", "paused"]);
    assert!(ok, "{err}");
    fs::write(p.dir.join("sessions"), "").unwrap();
    let (ok, out, err) = p.run(&["restore"]);
    assert!(ok, "{err}\n{out}");
    assert!(!out.contains("pausedw"), "{out}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(!sessions.contains("mx-pausedw"), "{sessions}");
}

/// A vanished session is finished, not a quiet success with a `running` label.
#[test]
fn wait_reports_an_exited_worker_as_finished() {
    let p = Project::new("wait-exited");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "gone", "--task", "x"]);
    assert!(ok, "{err}");
    fs::write(p.dir.join("sessions"), "").unwrap();
    let (ok, out, err) = p.run(&["worker", "wait", "gone", "--timeout", "2"]);
    assert!(ok, "{err}\n{out}");
    assert!(out.contains("gone=exited"), "{out}");
    assert!(out.contains("finished: gone"), "{out}");
    assert!(!out.contains("gone=running"), "{out}");
}

#[test]
fn forget_removes_the_omp_session_directory() {
    let p = Project::new("omp-forget");
    write_omp_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "alpha", "--task", "x"]);
    assert!(ok, "{err}");
    let dir = p.dir.join(".multiplexeur/omp/sessions/mx-alpha");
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
    let workers = p.dir.join(".multiplexeur/workers");
    for entry in fs::read_dir(&workers).unwrap().flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
            fs::remove_file(entry.path()).unwrap();
        }
    }
    let (ok, _, err) = p.run(&["worker", "kill", "orphan", "--forget"]);
    assert!(ok, "{err}");
    let sessions = fs::read_to_string(p.dir.join("sessions")).unwrap();
    assert!(!sessions.contains("mx-orphan"), "{sessions}");
}

/// `submit-result` is the one command that both records a status and leaves a
/// report behind: the line first, in the outbox, then the status. A parent that
/// waits on the status and then reads must always find the line.
#[test]
fn submit_result_writes_a_line_then_the_status() {
    let p = Project::new("submit-result");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, out, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "wrote the parser",
        "--files",
        "src/a.rs, src/b.rs",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("reporter done"), "{out}");
    let outbox = p.dir.join("sandbox/reporter/OUTBOX.jsonl");
    assert!(out.contains(outbox.to_str().unwrap()), "{out}");
    let text = fs::read_to_string(&outbox).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    let line = text.trim_end();
    assert!(line.starts_with("{\"kind\":\"result\","), "{line}");
    assert!(line.contains("\"ok\":true"), "{line}");
    assert!(line.contains("\"status\":\"done\""), "{line}");
    assert!(line.contains("\"summary\":\"wrote the parser\""), "{line}");
    assert!(
        line.contains("\"files\":[\"src/a.rs\",\"src/b.rs\"]"),
        "{line}"
    );
    assert!(line.ends_with("}"), "{line}");
    // The record follows the line, and the status is terminal, so a waiting
    // parent returns.
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    let reporter = json.split("\"name\":\"reporter\"").nth(1).unwrap();
    assert!(reporter.contains("\"status\":\"done\""), "{json}");
    assert!(reporter.contains("\"has_outbox\":true"), "{json}");
}

/// A failed task must not read as a success: `--fail` sets the error status and
/// says so on the line.
#[test]
fn submit_result_failure_is_recorded_as_error() {
    let p = Project::new("submit-fail");
    write_config(&p.dir);
    spawn_one(&p, "stuck");
    let (ok, out, err) = p.run(&[
        "worker",
        "submit-result",
        "stuck",
        "--fail",
        "--summary",
        "tests red",
        "--blocked",
        "needs a decision on the schema",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("stuck error"), "{out}");
    let line = fs::read_to_string(p.dir.join("sandbox/stuck/OUTBOX.jsonl")).unwrap();
    assert!(line.contains("\"ok\":false"), "{line}");
    assert!(line.contains("\"status\":\"error\""), "{line}");
    assert!(
        line.contains("\"blocked\":\"needs a decision on the schema\""),
        "{line}"
    );
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        json.split("\"name\":\"stuck\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"error\""),
        "{json}"
    );
}

/// Inside a worker the name is implicit, and `--stdin` lets a long report in
/// without ever writing a second line: the reader splits on newlines.
#[test]
fn submit_result_infers_the_agent_and_folds_stdin_to_one_line() {
    let p = Project::new("submit-stdin");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "child", "--task", "y"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "child"), ("MX_PARENT", "lead")];
    let (ok, out, err) = p.run_stdin(
        &["worker", "submit-result", "--stdin"],
        "first line\nsecond line\n",
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains("child done"), "{out}");
    let text = fs::read_to_string(p.dir.join("sandbox/child/OUTBOX.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.contains("\"summary\":\"first line second line\""),
        "{text}"
    );
    // Without a name and without an identity there is nothing to report for.
    let (ok, _, err) = p.run(&["worker", "submit-result", "--summary", "x"]);
    assert!(!ok);
    assert!(err.contains("MX_AGENT"), "{err}");
    // --stdin and --summary are two answers to the same question.
    let (ok, _, err) = p.run_env(
        &["worker", "submit-result", "--summary", "x", "--stdin"],
        &env,
    );
    assert!(!ok);
    assert!(err.contains("--stdin"), "{err}");
    let (ok, _, err) = p.run_env(&["worker", "submit-result", "--nope"], &env);
    assert!(!ok);
    assert!(err.contains("usage: mx worker submit-result"), "{err}");
}

/// The whole point of the mapping: a `parent-only` worker holds exactly
/// `message_parent`, so reporting is the one thing it must be able to do.
/// `mx worker status` stays refused — that is why the brief no longer tells a
/// restricted worker to finish with it.
#[test]
fn a_parent_only_worker_can_report_but_cannot_set_a_status() {
    let p = Project::new("submit-parent-only");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "quiet",
        "--task",
        "y",
        "--mx-tools",
        "parent-only",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "quiet"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "status", "done"], &env);
    assert!(!ok);
    assert!(err.contains("set_worker_status"), "{err}");
    let (ok, out, err) = p.run_env(&["worker", "submit-result", "--summary", "answered"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("quiet done"), "{out}");
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        json.split("\"name\":\"quiet\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"done\""),
        "{json}"
    );
}

/// The report travels back through the same cursor as any other outbox line, so
/// the parent's second read is empty rather than a duplicate.
#[test]
fn a_result_is_read_back_exactly_once() {
    let p = Project::new("submit-readback");
    write_config(&p.dir);
    spawn_one(&p, "reporter");
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "done deal",
    ]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 1, "{out}");
    assert!(out.contains("done deal"), "{out}");
    let (ok, out, err) = p.run(&["worker", "inbox", "reporter", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("\"line\":").count(), 0, "{out}");

    // The MCP tool is the same read: `read_worker` with inbox:true.
    let (ok, _, err) = p.run(&[
        "worker",
        "submit-result",
        "reporter",
        "--summary",
        "second report",
    ]);
    assert!(ok, "{err}");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"read_worker\",\"arguments\":{\"name\":\"reporter\",\"inbox\":true}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("second report"), "{out}");
    assert!(out.contains("Outbox:"), "{out}");
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("Cursor: "), "{out}");
    assert!(out.contains("\\n\\n[]"), "second read must be empty: {out}");
}

/// A worker with no outbox is an empty read, and a terminal read still works
/// on the same worker: `inbox` is a mode, not a replacement.
#[test]
fn read_worker_inbox_without_an_outbox_is_empty_not_an_error() {
    let p = Project::new("submit-no-outbox");
    write_config(&p.dir);
    spawn_one(&p, "silent");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"read_worker\",\"arguments\":{\"name\":\"silent\",\"inbox\":true}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("Cursor: null"), "{out}");
    assert!(out.contains("\\n\\n[]"), "{out}");
    let request = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{",
        "\"name\":\"read_worker\",\"arguments\":{\"name\":\"silent\"}}}\n"
    );
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("hello from fake pane"), "{out}");
}

/// A status a worker reported from inside a sandbox must not survive the host
/// setting one afterwards. The channel is consumed by the next refresh, and it
/// carries an older timestamp than the record it would overwrite.
#[test]
fn setting_a_status_on_the_host_clears_a_stale_channel() {
    let p = Project::new("status-stale");
    write_config(&p.dir);
    spawn_one(&p, "quiet");
    let record = fs::read_dir(p.dir.join(".multiplexeur/workers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .unwrap();
    let stem = record.file_stem().unwrap().to_str().unwrap().to_string();
    let channel = p
        .dir
        .join(".multiplexeur/status")
        .join(format!("{stem}.status"));
    fs::create_dir_all(channel.parent().unwrap()).unwrap();
    fs::write(&channel, "waiting\n1\n").unwrap();
    let (ok, _, err) = p.run(&["worker", "status", "quiet", "done"]);
    assert!(ok, "{err}");
    assert!(
        !channel.exists(),
        "the channel must be consumed by the write"
    );
    let (ok, json, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    assert!(
        json.split("\"name\":\"quiet\"")
            .nth(1)
            .unwrap()
            .contains("\"status\":\"done\""),
        "{json}"
    );
}

/// The objective is one document a whole team shares: the slug lands on the
/// record, the text reaches the worker's brief, and `--objective` accepts any
/// spelling of the same name.
#[test]
fn spawn_records_the_objective_and_passes_it_in_the_brief() {
    let p = Project::new("objective-brief");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "objective",
        "write",
        "De-risk mx",
        "Goal: simplify worker communication.",
        "Acceptance: cargo test green.",
    ]);
    assert!(ok, "{err}");
    assert!(p
        .dir
        .join(".multiplexeur/objectives/de-risk-mx.md")
        .is_file());

    // A second write refuses to clobber, and --force replaces.
    let (ok, _, err) = p.run(&["objective", "write", "de-risk-mx", "nope"]);
    assert!(!ok);
    assert!(err.contains("--force"), "{err}");
    let (ok, _, err) = p.run(&[
        "objective",
        "write",
        "de-risk-mx",
        "Goal: the replacement.",
        "--force",
    ]);
    assert!(ok, "{err}");
    let (ok, shown, err) = p.run(&["objective", "show", "de-risk-mx"]);
    assert!(ok, "{err}");
    assert!(shown.contains("Goal: the replacement."), "{shown}");

    // The spelling of --objective does not matter: both fold to one slug.
    for (i, spelling) in ["de-risk-mx", "De-risk mx"].iter().enumerate() {
        let (ok, _, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            format!("team-{}", i).as_str(),
            "--task",
            "work",
            "--objective",
            spelling,
        ]);
        assert!(ok, "{err}");
    }
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    assert!(json.contains("\"objective\":\"de-risk-mx\""), "{json}");
    assert!(!json.contains("\"objective\":\"\""), "{json}");

    // The brief the harness received carries the shared text.
    let logged = p.logged();
    assert!(
        logged.contains("You share the objective `de-risk-mx`"),
        "{logged}"
    );
    assert!(logged.contains("Goal: the replacement."), "{logged}");

    // A worker without --objective keeps an empty slug and an unbranded brief.
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "loner", "--task", "work"]);
    assert!(ok, "{err}");
    let (_, json, _) = p.run(&["worker", "list", "--json"]);
    let loner = json.split("\"name\":\"loner\"").nth(1).unwrap();
    assert!(loner.contains("\"objective\":\"\""), "{json}");

    // Filtering by objective keeps exactly its team.
    let (_, filtered, _) = p.run(&["worker", "list", "--objective", "De-risk mx", "--json"]);
    assert!(filtered.contains("\"name\":\"team-0\""), "{filtered}");
    assert!(filtered.contains("\"name\":\"team-1\""), "{filtered}");
    assert!(!filtered.contains("\"name\":\"loner\""), "{filtered}");
}

/// An objective nobody wrote down still binds its workers: the record carries
/// the slug, and the brief says the document is missing instead of failing the
/// spawn. `mx objective list` names those workers so the count is honest.
#[test]
fn an_unwritten_objective_is_recorded_and_reported() {
    let p = Project::new("objective-missing");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "ghost",
        "--task",
        "work",
        "--objective",
        "never-written",
    ]);
    assert!(ok, "{err}");
    assert!(p.logged().contains("not written yet"), "{}", p.logged());
    let (ok, listed, err) = p.run(&["objective", "list"]);
    assert!(ok, "{err}");
    assert!(
        listed.contains("workers with no document: never-written"),
        "{listed}"
    );
    // show names the path it looked for instead of pretending it exists.
    let (ok, _, err) = p.run(&["objective", "show", "never-written"]);
    assert!(!ok);
    assert!(err.contains("no objective named"), "{err}");
}

/// `mx objective write --stdin` takes the text from a pipe, and `rm` removes
/// the document while the workers that carry the slug keep running.
#[test]
fn objective_write_reads_stdin_and_rm_keeps_workers() {
    let p = Project::new("objective-stdin");
    write_config(&p.dir);
    let (ok, _, err) = p.run_stdin(
        &["objective", "write", "piped", "--stdin"],
        "line one\nline two\n",
        &[],
    );
    assert!(ok, "{err}");
    let (ok, shown, err) = p.run(&["objective", "show", "piped"]);
    assert!(ok, "{err}");
    assert!(shown.contains("line two"), "{shown}");
    let (ok, _, err) = p.run(&["objective", "rm", "piped"]);
    assert!(ok, "{err}");
    assert!(!p.dir.join(".multiplexeur/objectives/piped.md").is_file());
    let (ok, _, err) = p.run(&["objective", "rm", "piped"]);
    assert!(!ok);
    assert!(err.contains("no objective named"), "{err}");
}

/// The shared objective belongs to the orchestrator. A restricted worker holds
/// `spawn_worker` in this test and still cannot rewrite the document its team
/// read: a goal that moves under the workers is worse than no goal.
#[test]
fn a_restricted_worker_cannot_write_the_shared_objective() {
    let p = Project::new("objective-locked");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "writer", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "locked",
        "--task",
        "y",
        "--mx-tools",
        "spawn_worker,message_parent",
    ]);
    assert!(ok, "{err}");
    // The orchestrator (no caller identity) may write it.
    let (ok, out, err) = p.run(&["objective", "write", "shared", "the goal"]);
    assert!(ok, "{err}");
    assert!(out.contains("shared"), "{out}");
    let env = [("MX_AGENT", "locked"), ("MX_PARENT", "writer")];
    let (ok, _, err) = p.run_env(&["objective", "write", "shared", "moved"], &env);
    assert!(!ok, "a restricted worker rewrote the objective");
    assert!(err.contains("not allowed: mx objective write"), "{err}");
    let (ok, _, err) = p.run_env(&["objective", "rm", "shared"], &env);
    assert!(!ok, "{err}");
    // The document is untouched and still readable by the worker.
    let (ok, shown, err) = p.run_env(&["objective", "show", "shared"], &env);
    assert!(ok, "{err}");
    assert!(shown.contains("the goal"), "{shown}");
}

/// A team is one call: the spec file names every member, mx pre-flights all of
/// them, and the report says which half of the contract happened. Tests the
/// real argv through the fake tmux log, not an internal function.
#[test]
fn spawn_team_starts_every_member_from_one_spec() {
    let p = Project::new("team");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "de-risk-mx", "Goal: harden spawn"]);
    assert!(ok, "{err}");
    let spec = p.dir.join("team.json");
    fs::write(
        &spec,
        r#"{
  "objective": "de-risk-mx",
  "workers": [
    {"name": "api", "task": "harden the api"},
    {"name": "cli", "task": "harden the cli", "harness": "codex"},
    {"name": "docs", "task": "write it down", "mx_tools": "message_parent"}
  ]
}"#,
    )
    .unwrap();
    let (ok, out, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert!(out.contains("\"created\":["), "{out}");
    assert!(out.contains("\"failed\":[]"), "{out}");
    for name in ["api", "cli", "docs"] {
        assert!(out.contains(&format!("\"name\":\"{}\"", name)), "{out}");
    }
    // Every member is on the record with the objective and the same parent.
    let (ok, listed, err) = p.run(&["worker", "list", "--json"]);
    assert!(ok, "{err}");
    for name in ["api", "cli", "docs"] {
        assert!(listed.contains(&format!("\"name\":\"{}\"", name)), "{listed}");
    }
    assert_eq!(listed.matches("\"objective\":\"de-risk-mx\"").count(), 3, "{listed}");
    // One team, one objective: the document is folded into each brief. The
    // count is per harness delivery (MX_BRIEF plus the harness's own system
    // prompt), so assert membership rather than an exact duplication count.
    let log = p.logged();
    assert!(
        log.matches("You share the objective `de-risk-mx`").count() >= 3,
        "{log}"
    );
    assert!(log.contains("Goal: harden spawn"), "{log}");
    // A member inheriting the parent policy is not restricted; the one that
    // named message_parent carries exactly that.
    assert!(listed.contains("\"mx_tools\":[\"message_parent\"]"), "{listed}");
}

/// The whole batch is checked before a single session exists, because a tmux
/// session cannot be rolled back. A failed pre-flight must start nothing.
#[test]
fn spawn_team_preflights_the_whole_batch_first() {
    let p = Project::new("team-preflight");
    write_config(&p.dir);
    let spec = p.dir.join("bad.json");
    fs::write(
        &spec,
        r#"{"workers": [
  {"name": "same", "task": "one"},
  {"name": "same", "task": "two"}
]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok, "a repeated name was accepted");
    assert!(err.contains("repeats the name `same`"), "{err}");
    assert!(
        !p.logged().contains("new-session"),
        "a rejected batch started a session:\n{}",
        p.logged()
    );

    fs::write(
        &spec,
        r#"{"workers": [
  {"name": "good", "task": "fine"},
  {"name": "wrong", "task": "x", "harness": "no-such-harness"}
]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("no-such-harness"), "{err}");
    // The report names the member that failed, not the whole batch: an
    // orchestrator rereads the spec it passed, it does not parse prose.
    assert!(err.contains("wrong"), "the error must name the member:\n{err}");
    assert!(err.contains("worker 2"), "the error must index the member:\n{err}");
    assert!(!p.logged().contains("new-session"), "{}", p.logged());

    fs::write(
        &spec,
        r#"{"workers": [{"name": "silent", "task": "   "}]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("has no task"), "{err}");

    fs::write(&spec, r#"{"workers": []}"#).unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("at least one worker"), "{err}");

    fs::write(&spec, r#"{"objective": "lonely"}"#).unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok);
    assert!(err.contains("`workers` array"), "{err}");
}

/// Two members whose names differ only in punctuation map to one tmux
/// session; mx must notice before creating either.
#[test]
fn spawn_team_refuses_two_members_that_share_a_session_name() {
    let p = Project::new("team-session-clash");
    write_config(&p.dir);
    let spec = p.dir.join("clash.json");
    fs::write(
        &spec,
        r#"{"workers": [
  {"name": "api/v1", "task": "one"},
  {"name": "api v1", "task": "two"}
]}"#,
    )
    .unwrap();
    let (ok, _, err) = p.run(&["worker", "spawn-team", "--file", spec.to_str().unwrap()]);
    assert!(!ok, "two members claimed one session");
    assert!(err.contains("both map to session"), "{err}");
    assert!(!p.logged().contains("new-session"), "{}", p.logged());
}

/// The MCP tool and the CLI verb are one implementation: same spec parser,
/// same report, so a harness and an operator cannot disagree.
#[test]
fn spawn_team_is_reachable_through_mcp() {
    let p = Project::new("team-mcp");
    write_config(&p.dir);
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"spawn_team\",\"arguments\":{\"objective\":\"sweep\",\"workers\":[{\"name\":\"one\",\"task\":\"a\"},{\"name\":\"two\",\"task\":\"b\"}]}}}\n";
    let out = mcp_call(&p, &[], request);
    assert!(out.contains("\"isError\":false"), "{out}");
    // The tool result is a string, so the report's own quotes arrive escaped.
    assert!(out.contains(r#"\"created\":["#), "{out}");
    assert!(out.contains(r#"\"name\":\"one\""#), "{out}");
    assert!(out.contains(r#"\"name\":\"two\""#), "{out}");
    assert!(out.contains(r#"\"failed\":[]"#), "{out}");
    let (ok, listed, err) = p.run(&["worker", "list", "--json", "--objective", "sweep"]);
    assert!(ok, "{err}");
    assert!(listed.contains("\"name\":\"one\""), "{listed}");
    assert!(listed.contains("\"name\":\"two\""), "{listed}");
}

/// A restricted worker holding spawn_worker must not fan out: the batch verb
/// is its own capability.
#[test]
fn a_spawn_worker_policy_does_not_grant_spawn_team() {
    let p = Project::new("team-policy");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "lead",
        "--task",
        "x",
        "--mx-tools",
        "spawn_worker",
    ]);
    assert!(ok, "{err}");
    let spec = p.dir.join("t.json");
    fs::write(&spec, r#"{"workers": [{"name": "kid", "task": "y"}]}"#).unwrap();
    let env = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn-team", "--file", spec.to_str().unwrap()],
        &env,
    );
    assert!(!ok, "a spawn_worker-only worker started a team");
    assert!(err.contains("not allowed: spawn_team"), "{err}");
}

/// depth is the fan-out knob: one hop is the direct children, two reaches the
/// grandchildren, and both surfaces answer from the same walk.
#[test]
fn children_depth_reaches_the_whole_subtree() {
    let p = Project::new("children-depth");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "spawn", "--name", "leaf", "--task", "y"], &lead);
    assert!(ok, "{err}");
    let leaf = [("MX_AGENT", "leaf"), ("MX_PARENT", "lead")];
    let (ok, _, err) = p.run_env(&["worker", "spawn", "--name", "bud", "--task", "z"], &leaf);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "other", "--task", "w"]);
    assert!(ok, "{err}");

    let (ok, one, err) = p.run_env(&["worker", "children", "--json"], &lead);
    assert!(ok, "{err}");
    assert!(one.contains("\"name\":\"leaf\""), "{one}");
    assert!(!one.contains("\"name\":\"bud\""), "{one}");
    assert!(!one.contains("\"name\":\"other\""), "{one}");

    let (ok, two, err) = p.run_env(&["worker", "children", "--json", "--depth", "2"], &lead);
    assert!(ok, "{err}");
    assert!(two.contains("\"name\":\"leaf\""), "{two}");
    assert!(two.contains("\"name\":\"bud\""), "{two}");
    assert!(!two.contains("\"name\":\"other\""), "{two}");

    // A grandchild broadcasts to its own subtree, not to its leader's.
    let (ok, bud, err) = p.run_env(&["worker", "children", "--json", "--depth", "3"], &leaf);
    assert!(ok, "{err}");
    assert!(bud.contains("\"name\":\"bud\""), "{bud}");
    assert!(!bud.contains("\"name\":\"leaf\""), "{bud}");

    let (ok, _, err) = p.run_env(&["worker", "children", "--depth", "0"], &lead);
    assert!(!ok, "zero hops is not a subtree");
    assert!(err.contains("at least 1"), "{err}");
    let (ok, _, err) = p.run_env(&["worker", "children", "--depth", "many"], &lead);
    assert!(!ok);
    assert!(err.contains("invalid depth"), "{err}");
    let (ok, _, err) = p.run_env(&["worker", "children", "--nope"], &lead);
    assert!(!ok);
    assert!(err.contains("unknown children option"), "{err}");
}

/// The broadcast tool carries the same depth argument, so a leader addresses
/// the squad it can see.
#[test]
fn message_children_reaches_grandchildren_with_depth() {
    let p = Project::new("children-mcp-depth");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    p.run_env(&["worker", "spawn", "--name", "leaf", "--task", "y"], &lead);
    let leaf = [("MX_AGENT", "leaf"), ("MX_PARENT", "lead")];
    p.run_env(&["worker", "spawn", "--name", "bud", "--task", "z"], &leaf);

    let one = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"message_children\",\"arguments\":{\"message\":\"hold\"}}}\n";
    let out = mcp_call(&p, &lead, one);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("Sent to: leaf."), "{out}");
    let stamped = p.logged();
    assert!(stamped.contains("leaf"), "{stamped}");

    let two = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"message_children\",\"arguments\":{\"message\":\"hold\",\"depth\":2}}}\n";
    let out = mcp_call(&p, &lead, two);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("leaf"), "{out}");
    assert!(out.contains("bud"), "depth 2 skipped the grandchild: {out}");

    let bad = "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"message_children\",\"arguments\":{\"message\":\"x\",\"depth\":0}}}\n";
    let out = mcp_call(&p, &lead, bad);
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("at least 1"), "{out}");
}

#[test]
fn wait_scoped_to_an_objective_only_joins_that_team() {
    let p = Project::new("wait-objective");
    let (ok, _, err) = p.run(&["objective", "write", "sweep", "Goal: sweep"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker",
        "spawn",
        "--name",
        "member",
        "--objective",
        "sweep",
        "--task",
        "x",
    ]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "outsider", "--task", "x"]);
    assert!(ok, "{err}");
    // The member reported; the outsider is still running and is not part of
    // the wait at all, so it must not even appear in the report.
    let (ok, _, err) = p.run(&["worker", "status", "member", "done"]);
    assert!(ok, "{err}");

    let (ok, out, err) = p.run(&["worker", "wait", "--objective", "sweep", "--timeout", "2"]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: member"), "{out}");
    assert!(!out.contains("outsider"), "the outsider leaked in: {out}");

    // A free-form spelling resolves to the same slug as the spawn flag.
    let (ok, out, err) = p.run(&["worker", "wait", "--objective", "Sweep", "--timeout", "2"]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: member"), "{out}");
}

#[test]
fn a_scoped_wait_settles_on_idle_output_only_when_asked() {
    let p = Project::new("wait-idle");
    for name in ["one", "two"] {
        let (ok, _, err) = p.run(&[
            "worker",
            "spawn",
            "--name",
            name,
            "--objective",
            "wave",
            "--task",
            "x",
        ]);
        assert!(ok, "{err}");
    }
    // Scoped by default means: only a reported status ends the wait. Both
    // panes are alive and quiet, which must not read as "finished".
    let (ok, out, err) = p.run(&["worker", "wait", "--objective", "wave", "--timeout", "1"]);
    assert!(ok, "{err}");
    assert!(out.contains("pending: one, two"), "{out}");
    assert!(!out.contains("(idle)"), "{out}");

    // Asking for the idle rule brings it back.
    let (ok, out, err) = p.run(&[
        "worker",
        "wait",
        "--objective",
        "wave",
        "--idle",
        "--timeout",
        "9",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("finished: one, two"), "{out}");
    assert!(out.contains("(idle)"), "{out}");
}

#[test]
fn waiting_on_an_objective_nobody_uses_is_an_error() {
    let p = Project::new("wait-no-scope");
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "solo", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _out, err) = p.run(&["worker", "wait", "--objective", "ghost", "--timeout", "1"]);
    assert!(!ok, "an empty scope must not read as a clean join");
    assert!(err.contains("no worker matches"), "{err}");
    assert!(err.contains("ghost"), "{err}");
}
#[test]
fn messages_verb_reads_the_log_and_honours_the_cursor() {
    let p = Project::new("messages-verb");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "kid", "--task", "x"]);
    assert!(ok, "{err}");

    // Nothing was ever sent: an empty read, not an error.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
    assert!(out.contains("\"cursor\":null"), "{out}");

    // A send lands. Its record names from (empty: the orchestrator's CLI),
    // to and the text.
    let (ok, _, err) = p.run(&["worker", "send", "kid", "hello there"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"kind\":\"message\""), "{out}");
    assert!(out.contains("\"from\":\"\""), "{out}");
    assert!(out.contains("\"to\":\"kid\""), "{out}");
    assert!(out.contains("hello there"), "{out}");
    let cursor = out
        .split("\"cursor\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("a cursor came back");

    // A plain read consumed it.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "cursor did not advance: {out}");

    // One more message lands; the stored cursor still sits before it.
    let (ok, _, err) = p.run(&["worker", "send", "kid", "second note"]);
    assert!(ok, "{err}");
    // --since replays everything after the first cursor without moving the
    // stored position, so the consuming read after it still owns the new
    // message.
    let (ok, out, err) = p.run(&[
        "worker", "messages", "kid", "--json", "--since", cursor,
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("second note"), "{out}");
    assert!(!out.contains("hello there"), "the replay began after line 1: {out}");
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("second note"),
        "the replay disturbed the stored cursor: {out}"
    );
    // And now it is consumed.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}

#[test]
fn a_failed_send_writes_nothing_to_the_message_log() {
    let p = Project::new("messages-failed");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "live", "--task", "x"]);
    assert!(ok, "{err}");
    // A send to a worker that never existed fails, and writes nothing.
    let (ok, _, _) = p.run(&["worker", "send", "ghost", "hello"]);
    assert!(!ok);
    let (ok, out, err) = p.run(&["worker", "messages", "live", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"lines\":[]"), "{out}");
}

/// True when any `send-keys` line targeted this worker's session.
fn sent_any(log: &str, name: &str) -> bool {
    log.lines()
        .any(|l| l.starts_with("send-keys") && l.contains(&format!("=mx-{}:", name)))
}

#[test]
fn broadcast_verb_reaches_live_members_of_an_objective() {
    let p = Project::new("broadcast-verb");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "sweep", "Goal"]);
    assert!(ok, "{err}");
    for name in ["alpha", "beta", "gamma"] {
        let (ok, _, err) = p.run(&[
            "worker", "spawn", "--name", name, "--objective", "sweep", "--task", "x",
        ]);
        assert!(ok, "{err}");
    }
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "outsider", "--task", "x",
    ]);
    assert!(ok, "{err}");

    let (ok, out, err) = p.run(&[
        "worker", "broadcast", "--objective", "sweep", "fall in",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: alpha, beta, gamma"), "{out}");
    assert!(out.contains("Failed: none"), "{out}");
    let log = p.logged();
    for name in ["alpha", "beta", "gamma"] {
        assert!(
            log.contains(&format!("send-keys -t =mx-{}: -l -- fall in", name)),
            "{name} did not get the text: {log}"
        );
    }
    assert!(!sent_any(p.logged().as_str(), "outsider"), "{log}");

    // A scope that matches nothing is an error, not a quiet success.
    let (ok, _, err) = p.run(&[
        "worker", "broadcast", "--objective", "nope", "hi",
    ]);
    assert!(!ok, "an empty scope must not exit 0");
    assert!(err.contains("no worker matches"), "{err}");
    assert!(err.contains("nope"), "{err}");

    // Neither selector is an argument error.
    let (ok, _, err) = p.run(&["worker", "broadcast", "hi"]);
    assert!(!ok);
    assert!(
        err.contains("--objective"),
        "the CLI phrasing names the flags: {err}"
    );
}

#[test]
fn a_broadcast_excludes_the_caller_and_rejects_a_dead_scope() {
    let p = Project::new("broadcast-dead");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let lead = [("MX_AGENT", "lead")];
    let (ok, _, err) =
        p.run_env(&["worker", "spawn", "--name", "kid", "--task", "y"], &lead);
    assert!(ok, "{err}");

    // A team leader addressing its own team does not message itself.
    let env = [("MX_AGENT", "lead"), ("MX_PARENT", "orchestrator")];
    let (ok, out, err) = p.run_env(
        &["worker", "broadcast", "--parent", "lead", "go"],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: kid"), "{out}");
    let logged = p.logged();
    let sent: Vec<&str> = logged
        .lines()
        .filter(|l| l.starts_with("send-keys"))
        .collect();
    assert!(
        sent.iter().all(|l| !l.contains("=mx-lead:")),
        "the caller was messaged: {sent:?}"
    );
    assert!(sent.iter().any(|l| l.contains("=mx-kid:")), "{sent:?}");

    // A scope with one dead member delivers to the living and reports
    // the dead one as failed, never silently skipping it.
    let lead_still = [("MX_AGENT", "lead")];
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "bud", "--task", "z"],
        &lead_still,
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&["worker", "kill", "kid"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&[
        "worker", "broadcast", "--parent", "lead", "go",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: bud"), "{out}");
    assert!(out.contains("kid: not running"), "{out}");

    // The dead-member case: a scope whose every member is dead matches
    // nothing, and an error says so instead of reporting a quiet success.
    let (ok, _, err) = p.run(&["worker", "kill", "bud"]);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run(&[
        "worker", "broadcast", "--parent", "lead", "go",
    ]);
    assert!(!ok, "an all-dead scope must not exit 0: {out} {err}");
    assert!(err.contains("no worker matches"), "{err}");

    // The message log still records what landed while kid was alive: the
    // kill closed the session, not the conversation.
    let (ok, out, err) = p.run(&["worker", "messages", "kid", "--json"]);
    assert!(ok, "{err}");
    assert!(out.contains("go"), "{out}");
}

#[test]
fn message_objective_tool_is_listed_gated_and_dispatched() {
    let p = Project::new("objective-tool");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "sweep", "Goal"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "member", "--objective", "sweep", "--task", "x",
    ]);
    assert!(ok, "{err}");
    let env = [("MX_AGENT", "member")];

    // The full inventory lists the new tool.
    let listed = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
    );
    assert!(listed.contains("message_objective"), "{listed}");

    // Dispatch from the orchestrator: a live worker of the objective
    // gets the message.
    let call = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"message_objective\",\"arguments\":{\"message\":\"hold\",\"objective\":\"sweep\"}}}\n";
    let out = mcp_call(&p, &[], call);
    assert!(out.contains("\"isError\":false"), "{out}");
    assert!(out.contains("Delivered to: member"), "{out}");
    // The caller itself is never a target: called by member, member is
    // the only worker of the objective, so the scope matches nothing.
    let out = mcp_call(
        &p,
        &[("MX_AGENT", "member")],
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"message_objective\",\"arguments\":{\"message\":\"hold\",\"objective\":\"sweep\"}}}\n",
    );
    assert!(
        out.contains("\"isError\":true"),
        "self-messaging must fail: {out}"
    );
    assert!(out.contains("no worker matches"), "{out}");
    let _ = env;

    // No selector is an argument error.
    let out = mcp_call(
        &p,
        &[],
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"message_objective\",\"arguments\":{\"message\":\"x\"}}}\n",
    );
    assert!(out.contains("\"isError\":true"), "{out}");
    assert!(out.contains("one of"), "{out}");
}

#[test]
fn a_broadcast_overlaps_its_sends_instead_of_serialising_the_gaps() {
    let p = Project::new("broadcast-overlap");
    write_config(&p.dir);
    let (ok, _, err) = p.run(&["objective", "write", "team", "Goal"]);
    assert!(ok, "{err}");
    for name in ["one", "two", "three"] {
        let (ok, _, err) = p.run(&[
            "worker", "spawn", "--name", name, "--objective", "team", "--task", "x",
        ]);
        assert!(ok, "{err}");
    }

    let (ok, out, err) = p.run(&[
        "worker", "broadcast", "--objective", "team", "sync now",
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("Delivered to: one, three, two"), "{out}");

    // The proof is ordering, not timing: every text send is stamped before
    // the first Enter, which can only happen when the three 100 ms gaps
    // run concurrently. Serialised, worker two's text would land after
    // worker one's Enter.
    let stamps = fs::read_to_string(p.dir.join("stamps.log")).unwrap();
    let texts: Vec<&str> = stamps
        .lines()
        .filter(|l| l.contains("-l -- sync now"))
        .collect();
    let enters: Vec<&str> = stamps
        .lines()
        .filter(|l| l.contains("send-keys") && l.ends_with("Enter"))
        .collect();
    assert_eq!(texts.len(), 3, "{stamps}");
    assert_eq!(enters.len(), 3, "{stamps}");
    let first_enter = enters
        .iter()
        .map(|l| l.split_whitespace().next().unwrap())
        .min()
        .unwrap();
    for text in &texts {
        let stamp = text.split_whitespace().next().unwrap();
        assert!(
            stamp < first_enter,
            "the text sends must precede the first Enter:\n{texts:?}\n{enters:?}"
        );
    }
}

/// The feedback tool writes one machine-wide line with the report, the context
/// the agent gave, and the identity mx knows. It is served even when the
/// calling worker's policy allows no tools at all.
#[test]
fn report_feedback_stores_report_and_context_for_any_policy() {
    let p = Project::new("feedback-mcp");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let file_arg = file.to_str().unwrap();

    let (ok, _, err) = p.run(&["worker", "spawn", "--name", "lead", "--task", "x"]);
    assert!(ok, "{err}");
    let (ok, _, err) = p.run_env(
        &["worker", "spawn", "--name", "api", "--task", "y"],
        &[("MX_AGENT", "lead")],
    );
    assert!(ok, "{err}");
    let (ok, _, err) = p.run(&[
        "worker", "spawn", "--name", "mute", "--task", "z", "--mx-tools", "none",
    ]);
    assert!(ok, "{err}");

    let env = [
        ("MX_AGENT", "api"),
        ("MX_PARENT", "lead"),
        ("MX_FEEDBACK_FILE", file_arg),
    ];
    let out = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"report_feedback\",\"arguments\":{\"feedback\":\"save button hangs\",\"context\":\"clicked twice after login\"}}}\n",
    );
    assert!(out.contains("\"isError\":false"), "{out}");

    // A `none` worker still reaches the tool: it is outside the gate.
    let mute = [
        ("MX_AGENT", "mute"),
        ("MX_FEEDBACK_FILE", file_arg),
    ];
    let out = mcp_call(
        &p,
        &mute,
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"report_feedback\",\"arguments\":{\"feedback\":\"no tools work\",\"context\":\"policy none\"}}}\n",
    );
    assert!(out.contains("\"isError\":false"), "{out}");

    let raw = fs::read_to_string(&file).unwrap();
    assert_eq!(raw.lines().count(), 2, "{raw}");
    assert!(raw.contains("save button hangs"), "{raw}");
    assert!(raw.contains("clicked twice after login"), "{raw}");
    assert!(raw.contains("\"worker\":\"api\""), "{raw}");
    assert!(raw.contains("\"parent\":\"lead\""), "{raw}");
    assert!(raw.contains(&format!("\"root\":\"{}\"", p.dir.display())), "{raw}");
    assert!(raw.contains("\"harness\":"), "{raw}");
    assert!(raw.contains("no tools work"), "{raw}");

    // An empty report is a business error, not a silent append.
    let out = mcp_call(
        &p,
        &env,
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"report_feedback\",\"arguments\":{\"feedback\":\"   \"}}}\n",
    );
    assert!(out.contains("\"isError\":true"), "{out}");
    assert_eq!(fs::read_to_string(&file).unwrap().lines().count(), 2);
}

/// The CLI is the other end of the same channel: report, list and path.
#[test]
fn feedback_cli_reports_and_reads_the_global_box() {
    let p = Project::new("feedback-cli");
    write_config(&p.dir);
    let file = p.dir.join("feedback.jsonl");
    let file_arg = file.to_str().unwrap();
    let env = [
        ("MX_FEEDBACK_FILE", file_arg),
        ("MX_AGENT", "writer"),
        ("MX_PARENT", "lead"),
    ];

    let (ok, out, err) = p.run_env(
        &[
            "feedback", "report", "--feedback", "line one\nline two", "--context", "after deploy",
        ],
        &env,
    );
    assert!(ok, "{err}");
    assert!(out.contains(file_arg), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "list", "--json"], &env);
    assert!(ok, "{err}");
    assert!(out.starts_with('['), "{out}");
    assert!(out.contains("line one\\nline two"), "{out}");
    assert!(out.contains("after deploy"), "{out}");
    assert!(out.contains("\"worker\":\"writer\""), "{out}");
    assert!(out.contains("\"parent\":\"lead\""), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "list"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("worker=writer"), "{out}");
    assert!(out.contains("feedback: line one"), "{out}");

    let (ok, out, err) = p.run_env(&["feedback", "path"], &env);
    assert!(ok, "{err}");
    assert_eq!(out.trim(), file_arg);

    // `--limit` keeps only the last N reports.
    let (ok, _, err) = p.run_env(
        &["feedback", "report", "--feedback", "second", "--stdin"],
        &env,
    );
    assert!(!ok, "a missing --feedback body with --stdin is empty: {err}");
    let (ok, _, err) = p.run_env(&["feedback", "report", "--feedback", "second"], &env);
    assert!(ok, "{err}");
    let (ok, out, err) = p.run_env(&["feedback", "list", "--json", "--limit", "1"], &env);
    assert!(ok, "{err}");
    assert!(out.contains("second"), "{out}");
    assert!(!out.contains("line one"), "{out}");
}

/// The two "free" harnesses reject a positional prompt on their command line,
/// so mx types the task into the pane. These tests pin both halves: the launch
/// argv carries no task, and the send does. Multiline sends travel through a
/// tmux buffer, so the payload is read from the file the fake tmux recorded.
fn sent_texts(p: &Project) -> String {
    let stamps = fs::read_to_string(p.dir.join("stamps.log")).unwrap_or_default();
    let buffers = fs::read_to_string(p.dir.join("buffers.log")).unwrap_or_default();
    format!("{stamps}\n{buffers}")
}

#[test]
fn freepi_spawn_wires_pi_files_trusts_the_project_and_types_the_task() {
    let p = Project::new("freepi-spawn");
    // The default config, so the shipped command and resume flag are pinned.
    let home = p.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let task = "summarise the parser";
    let (ok, _, err) = p.run_env(
        &[
            "worker", "spawn", "--name", "alpha", "--harness", "freepi", "--task", task,
        ],
        &[("HOME", &home_s)],
    );
    assert!(ok, "{err}");

    let command = respawn_commands(&p.logged()).pop().unwrap();
    // free-pi is started through npx, and no prompt is appended to argv.
    assert!(command.contains("npx"), "{command}");
    assert!(command.contains("-y free-pi-cli@latest"), "{command}");
    assert!(!command.contains(task), "{command}");
    // free-pi exits on `-e`, so no extension argument may be invented.
    assert!(!command.contains(" -e "), "{command}");

    // The per-worker MCP file is Pi's, and the trust entry is what stops
    // free-pi from asking a question a worker cannot answer.
    let mcp = fs::read_to_string(p.dir.join(".pi/mcp.json")).unwrap();
    assert!(mcp.contains("\"mx\""), "{mcp}");
    let trust = fs::read_to_string(home.join(".free-pi/agent/trust.json")).unwrap();
    let root = fs::canonicalize(&p.dir).unwrap().display().to_string();
    assert!(trust.contains(&root), "{trust}");

    let sends = sent_texts(&p);
    assert!(sends.contains(task), "{sends}");
    // free-pi is typed as one literal line, never as a bracketed paste (that
    // wedged its editor), and gets a burst of Enters: it drops the first one
    // after painting its TUI.
    assert!(!p.logged().contains("paste-buffer"), "{}", p.logged());
    let enters = p
        .logged()
        .lines()
        .filter(|line| line.ends_with("Enter"))
        .count();
    assert!(enters >= 3, "expected a burst of Enters, saw {enters}");

    // A resume reuses the saved conversation: `--continue` in argv and no
    // second copy of the task typed into the pane.
    let (ok, _, err) = p.run_env(&["worker", "restart", "alpha"], &[("HOME", &home_s)]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("--continue"), "{command}");
    assert_eq!(sent_texts(&p).matches(task).count(), 1, "{}", sent_texts(&p));
    let (_, json, _) = p.run_env(&["worker", "list", "--json"], &[("HOME", &home_s)]);
    // The record keeps the original task for the dashboard, but a resumed
    // worker starts waiting: its conversation already has the prompt.
    assert!(json.contains(task), "{json}");
    assert!(json.contains("\"status\":\"waiting\""), "{json}");
}

#[test]
fn freebuff_spawn_trusts_agents_writes_its_mcp_file_and_types_the_task() {
    let p = Project::new("freebuff-spawn");
    let task = "port the vendored crate";
    let (ok, _, err) = p.run_env(
        &[
            "worker",
            "spawn",
            "--name",
            "beta",
            "--harness",
            "freebuff",
            "--task",
            task,
        ],
        &[],
    );
    assert!(ok, "{err}");

    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("freebuff"), "{command}");
    // Without this freebuff stops on a trust prompt the worker cannot answer.
    assert!(command.contains("--trust-agents"), "{command}");
    assert!(!command.contains(task), "{command}");

    // freebuff only reads project servers from `.agents/mcp.json`, and its
    // schema is strict: no cwd, no timeout.
    let mcp = fs::read_to_string(p.dir.join(".agents/mcp.json")).unwrap();
    assert!(mcp.contains("\"mcpServers\""), "{mcp}");
    assert!(mcp.contains("\"type\": \"stdio\""), "{mcp}");
    assert!(!mcp.contains("cwd"), "{mcp}");
    assert!(sent_texts(&p).contains(task), "{}", sent_texts(&p));
    // freebuff takes the prompt as one bracketed paste and needs no burst.
    let enters = p
        .logged()
        .lines()
        .filter(|line| line.ends_with("Enter"))
        .count();
    assert_eq!(enters, 2, "freebuff gets two Enters, saw {enters}");

    let (ok, _, err) = p.run(&["worker", "restart", "beta"]);
    assert!(ok, "{err}");
    let command = respawn_commands(&p.logged()).pop().unwrap();
    assert!(command.contains("--continue"), "{command}");
    // freebuff accepted `--continue` and still opened an empty chat, so the
    // restart types the task again instead of leaving the worker idle.
    assert_eq!(
        sent_texts(&p).matches(task).count(),
        2,
        "{}",
        sent_texts(&p)
    );
}

#[test]
fn install_wires_freepi_and_freebuff() {
    let p = Project::new("free-install");
    let home = p.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();

    let (ok, out, err) = p.run_env(&["install", "freepi"], &[("HOME", &home_s)]);
    assert!(ok, "{err}");
    assert!(out.contains(".pi/mcp.json"), "{out}");
    assert!(
        home.join(".free-pi/agent/trust.json").is_file(),
        "{out}"
    );
    assert!(p.dir.join("AGENTS.md").is_file());

    let (ok, out, err) = p.run(&["install", "freebuff"]);
    assert!(ok, "{err}");
    assert!(out.contains(".agents/mcp.json"), "{out}");
    let mcp = fs::read_to_string(p.dir.join(".agents/mcp.json")).unwrap();
    assert!(mcp.contains("\"mx\""), "{mcp}");

    // The generated instruction block names both harnesses.
    let instructions = fs::read_to_string(p.dir.join("AGENTS.md")).unwrap();
    assert!(instructions.contains("freepi"), "{instructions}");
    assert!(instructions.contains("freebuff"), "{instructions}");
}
