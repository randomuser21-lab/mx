#![allow(dead_code)]

// Shared harness for the mx integration tests, moved verbatim out of the old
// tests/integration.rs. Each tests/*.rs is its own crate, so every helper is
// `pub` and imported per file with `use common::*;`.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
pub fn mx() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mx"))
}

/// Remove every variable mx exports into a worker session. A test run from
/// inside an mx worker would otherwise inherit a policy, an identity or a
/// socket and fail for reasons unrelated to the code under test. Keep this
/// in sync with the spawn environment in src/worker.rs.
pub fn scrub_worker_env(command: &mut Command) {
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

pub struct Project {
    pub dir: PathBuf,
    pub logs: PathBuf,
    pub prime_log: PathBuf,
}

impl Project {
    pub fn new(tag: &str) -> Project {
        let dir =
            std::env::temp_dir().join(format!("mx-it-{}-{}-{}", tag, std::process::id(), stamp()));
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
  -V) echo "${{MX_FAKE_TMUX_VERSION:-tmux 3.8}}"; exit 0 ;;
  has-session) if [ -n "$MX_FAKE_TMUX_REBOOT" ] && [ ! -f {reboot} ]; then echo "error connecting to /tmp/tmux-1000/mx-it (No such file or directory)" >&2; exit 1; fi; if [ -n "$MX_FAKE_TMUX_FAIL" ]; then echo "error connecting to server" >&2; exit 1; fi; target="${{3#=}}"; if grep -qx "$target" {state}; then exit 0; else echo "can't find session: $target" >&2; exit 1; fi ;;
  new-session) name=""; prev=""; for a in "$@"; do if [ "$prev" = "-s" ]; then name="$a"; fi; prev="$a"; done; echo "$name" >> {state}; if [ -n "$MX_FAKE_TMUX_REBOOT" ]; then touch {reboot}; fi; exit 0 ;;
  list-sessions) cat {state} 2>/dev/null; exit 0 ;;
  list-panes) if [ -n "$MX_FAKE_TMUX_REBOOT" ] && [ ! -f {reboot} ]; then echo "error connecting to /tmp/tmux-1000/mx-it (No such file or directory)" >&2; exit 1; fi; case "$*" in
    # The liveness snapshot asks for command and activity too: four columns,
    # both for `-a` and for a single `-t <name>` target.
    *pane_current_command*)
      target=""; prev=""; for a in "$@"; do if [ "$prev" = "-t" ]; then target="${{a#=}}"; target="${{target%:}}"; fi; prev="$a"; done
      cmd="${{MX_FAKE_CMD:-omp}}"; act="${{MX_FAKE_ACTIVITY:-$(date +%s)}}"
      if [ -n "$target" ]; then
        if grep -qx "$target" {state} 2>/dev/null; then printf '%s\t0\t%s\t%s\n' "$target" "$cmd" "$act"; else printf '%s\t1\t%s\t%s\n' "$target" "$cmd" "$act"; fi
      else
        while IFS= read -r s; do [ -z "$s" ] && continue; printf '%s\t0\t%s\t%s\n' "$s" "$cmd" "$act"; done < {state} 2>/dev/null
      fi ;;
    *pane_dead*) target=""; prev=""; for a in "$@"; do if [ "$prev" = "-t" ]; then target="${{a#=}}"; target="${{target%:}}"; fi; prev="$a"; done; if [ -n "$target" ]; then if grep -qx "$target" {state}; then if [ -n "$MX_FAKE_PANE_DEAD" ]; then printf '1
'; else printf '0
'; fi; else printf '1
'; fi; else sed 's/$/\t0/' {state} 2>/dev/null; fi ;;
    # Identity resolution asks for `#{{pane_tty}} #{{session_name}}`. A test that
    # needs a pane to own the caller's tty sets MX_FAKE_PANE_TTY: the fake then
    # reports this process's controlling pty (from /proc/self/stat, the same
    # source mx reads) for every session. Unset keeps the old empty answer, so
    # no other test's identity path changes.
    *pane_tty*)
      if [ -n "$MX_FAKE_PANE_TTY" ]; then
        st=$(cat /proc/self/stat); rest=${{st##*) }}; set -- $rest; tn=$5
        if [ "$tn" != "0" ]; then
          maj=$(( (tn>>8)&0xfff )); min=$(( (tn&0xff)|((tn>>12)&0xfff00) ))
          if [ "$maj" = "136" ]; then pty="/dev/pts/$min"; else pty=""; fi
          if [ -n "$pty" ]; then while IFS= read -r s; do [ -z "$s" ] && continue; printf '%s %s\n' "$pty" "$s"; done < {state} 2>/dev/null; fi
        fi
      fi ;;
    *) exit 0 ;;
  esac ;;
  # A test that needs a pane holding unsubmitted text sets MX_FAKE_PANE to
  # that text; every other test keeps the fixed greeting.
  # A test that needs the alternate screen to differ from the primary sets
  # MX_FAKE_ALT; otherwise both return the same fixed text (the old behaviour).
  capture-pane) case "$*" in *-a*) printf '%s\n' "${{MX_FAKE_ALT-${{MX_FAKE_PANE-hello from fake pane}}}}" ;; *) printf '%s\n' "${{MX_FAKE_PANE-hello from fake pane}}" ;; esac; exit 0 ;;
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
            reboot = shell_quote(&dir.join("reboot-socket-gone").display().to_string()),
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

    pub fn run(&self, args: &[&str]) -> (bool, String, String) {
        self.run_env(args, &[])
    }

    pub fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(mx());
        command.args(args).current_dir(&self.dir).env("PATH", path);
        scrub_worker_env(&mut command);
        command.env("MX_STATE_MODE", "local");
        command.env("MX_STATE_HOME", self.dir.join("state-home"));
        command.env(
            "PRIME_AGENT_CODING_AGENT_DIR",
            self.dir.join("prime-agent-dir"),
        );
        // Isolate HOME from the developer's real one, so tests never depend
        // on the machine's global state.
        command.env("HOME", self.dir.join("test-home"));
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

    /// Like `run_env`, but runs mx on a real pty (via `script`) so it has a
    /// controlling terminal. Identity resolution matches the caller by its
    /// controlling tty, so a test that exercises that path needs a pty; the
    /// pty merges stderr into stdout, so callers check the combined output.
    pub fn run_pty_env(&self, args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut inner = shell_quote(&mx().display().to_string());
        for a in args {
            inner.push(' ');
            inner.push_str(&shell_quote(a));
        }
        let mut command = Command::new("script");
        command
            .args(["-qec", &inner, "/dev/null"])
            .current_dir(&self.dir)
            .env("PATH", path);
        scrub_worker_env(&mut command);
        command.env("MX_STATE_MODE", "local");
        command.env("MX_STATE_HOME", self.dir.join("state-home"));
        command.env("HOME", self.dir.join("test-home"));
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

    /// Like `run_env`, but in global state mode: the store lives under
    /// `state_home` (keyed by the project path) instead of `dir/.mx`.
    /// Used to prove the store survives the project folder being deleted.
    pub fn run_global(
        &self,
        args: &[&str],
        state_home: &Path,
        envs: &[(&str, &str)],
    ) -> (bool, String, String) {
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(mx());
        command.args(args).current_dir(&self.dir).env("PATH", path);
        scrub_worker_env(&mut command);
        command.env("MX_STATE_HOME", state_home);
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

    pub fn logged(&self) -> String {
        fs::read_to_string(&self.logs).unwrap_or_default()
    }

    /// Socket names passed through `tmux -L`; empty entries mean the default
    /// server. Lets tests prove which server a lifecycle command targeted.
    pub fn socket_log(&self) -> String {
        fs::read_to_string(self.dir.join("sockets")).unwrap_or_default()
    }

    /// Like `run_env`, for the tests that need a custom environment
    /// (`CODEX_HOME`, a fake agent dir) while still scrubbing every MX_*
    /// variable mx would otherwise inherit from the shell running the suite.
    pub fn run_extra(&self, args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
        use std::process::Command as StdCommand;
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = StdCommand::new(mx());
        command.args(args).current_dir(&self.dir).env("PATH", path);
        scrub_worker_env(&mut command);
        command.env("MX_STATE_MODE", "local");
        command.env("MX_STATE_HOME", self.dir.join("state-home"));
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
    pub fn run_stdin(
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
        command.env("MX_STATE_MODE", "local");
        command.env("MX_STATE_HOME", self.dir.join("state-home"));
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
    pub fn with_prime(&mut self, sessions: &str, catalog: &str) {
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

    pub fn prime_logged(&self) -> String {
        fs::read_to_string(&self.prime_log).unwrap_or_default()
    }

    pub fn timeline(&self) -> String {
        fs::read_to_string(self.dir.join("timeline.log")).unwrap_or_default()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub fn stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

/// Current unix time in seconds, the unit `window_activity` reports. A test
/// passes `epoch_secs() - 400` as `MX_FAKE_ACTIVITY` to make a live worker
/// look wedged without waiting four minutes.
pub fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The `wait` grace period for an unknown name, in whole seconds. The
/// integration tests drive the shipped binary, so they cannot import
/// `worker::UNKNOWN_NAME_GRACE_SECS`; this is the one place the two are tied
/// together, and a test derives its late-spawn delay from it.
pub const UNKNOWN_NAME_GRACE_SECS: u64 = 2;

pub fn write_config(dir: &Path) {
    fs::create_dir_all(dir.join(".mx")).unwrap();
    fs::write(
        dir.join(".mx/config.toml"),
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

pub fn write_omp_config(dir: &Path) {
    fs::create_dir_all(dir.join(".mx")).unwrap();
    fs::write(
        dir.join(".mx/config.toml"),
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

pub fn write_prime_config(dir: &Path) {
    fs::create_dir_all(dir.join(".mx")).unwrap();
    fs::write(
        dir.join(".mx/config.toml"),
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
pub fn prime_session(id: &str, cwd: &Path, created: &str, activity: &str) -> String {
    format!(
        r#"{{"sessionId":"{id}","sessionFile":"{file}","activeSessionId":"active-{id}","cwd":"{cwd}","lifecycle":"live","activity":"{activity}","isStreaming":false,"attachedClients":0,"created":"{created}","workerPid":123,"firstMessage":"task"}}"#,
        id = id,
        file = cwd.join(format!("{id}.jsonl")).display(),
        cwd = cwd.display(),
        activity = activity,
        created = created,
    )
}

pub fn now_rfc3339() -> String {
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
pub fn respawn_commands(log: &str) -> Vec<String> {
    log.lines()
        .filter(|line| line.starts_with("respawn-pane "))
        .map(str::to_string)
        .collect()
}

/// Feed one JSON-RPC line to `mx mcp` and return its response.
pub fn mcp_call(p: &Project, envs: &[(&str, &str)], request: &str) -> String {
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
    command.env("MX_STATE_MODE", "local");
    command.env("MX_STATE_HOME", p.dir.join("state-home"));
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

/// Encode a string as a JSON string literal, escaping control bytes the way
/// `registry::to_json` does, so a record fixture can carry the OSC and BEL
/// sequences a hostile harness would write.
pub fn json_lit(s: &str) -> String {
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
pub fn toml_escape_lit(s: &str) -> String {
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
pub fn write_record(
    dir: &Path,
    file: &str,
    name: &str,
    session: &str,
    harness: &str,
    status: &str,
    task: &str,
    parent: &str,
) {
    fs::create_dir_all(dir.join(".mx/workers")).unwrap();
    let record = format!(
        "{{\"name\":{},\"harness\":{},\"task\":{},\"dir\":{},\"session\":{},\"created\":1,\"updated\":1,\"status\":{},\"orchestrator\":\"\",\"parent\":{},\"depth\":0,\"socket\":\"\",\"mx_tools\":null}}",
        json_lit(name),
        json_lit(harness),
        json_lit(task),
        json_lit(&dir.display().to_string()),
        json_lit(session),
        json_lit(status),
        json_lit(parent),
    );
    fs::write(dir.join(".mx/workers").join(file), record).unwrap();
}

pub fn assert_no_escapes(stream: &str, what: &str) {
    assert!(
        !stream.contains('\x1b'),
        "{what} leaked a raw ESC byte: {stream:?}"
    );
    assert!(
        !stream.contains('\x07'),
        "{what} leaked a raw BEL byte: {stream:?}"
    );
}
/// Append raw bytes to a worker's outbox, creating `sandbox/<name>/` the way
/// a worker writes it.
pub fn outbox_append(project: &Project, name: &str, text: &str) {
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

pub fn spawn_one(p: &Project, name: &str) {
    let (ok, _, err) = p.run(&["worker", "spawn", "--name", name, "--task", "x"]);
    assert!(ok, "{err}");
}
/// True when any `send-keys` line targeted this worker's session.
pub fn sent_any(log: &str, name: &str) -> bool {
    log.lines()
        .any(|l| l.starts_with("send-keys") && l.contains(&format!("=mx-{}:", name)))
}
/// The two "free" harnesses reject a positional prompt on their command line,
/// so mx types the task into the pane. These tests pin both halves: the launch
/// argv carries no task, and the send does. Multiline sends travel through a
/// tmux buffer, so the payload is read from the file the fake tmux recorded.
pub fn sent_texts(p: &Project) -> String {
    let stamps = fs::read_to_string(p.dir.join("stamps.log")).unwrap_or_default();
    let buffers = fs::read_to_string(p.dir.join("buffers.log")).unwrap_or_default();
    format!("{stamps}\n{buffers}")
}
