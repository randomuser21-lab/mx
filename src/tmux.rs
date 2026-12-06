use std::env;
use std::process::{Command as Process, Output, Stdio};
use std::time::Duration;

pub use crate::backend::PaneInfo;

/// The tmux implementation of [`crate::backend::Backend`].
#[derive(Debug)]
pub struct Tmux {
    pub socket: String,
    /// The server version, parsed once from `-V` and cached on the handle.
    /// `None` until the first probe (or when the probe failed). A `OnceLock`
    /// rather than a cell is what keeps `Tmux` `Sync`, and so shareable as a
    /// `dyn Backend`.
    version: std::sync::OnceLock<Option<String>>,
}

impl Default for Tmux {
    fn default() -> Self {
        Tmux {
            socket: String::new(),
            version: std::sync::OnceLock::new(),
        }
    }
}

impl Clone for Tmux {
    fn clone(&self) -> Self {
        Tmux {
            socket: self.socket.clone(),
            version: self.version.clone(),
        }
    }
}

/// Upper bound on a single tmux subcommand. A wedged or absent server must
/// surface as an error, not block the dashboard's refresh thread forever.
const TMUX_TIMEOUT: Duration = Duration::from_secs(5);

/// Sanitized stderr of a failed tmux call. Every fallible method reports
/// through this one pipe so untrusted server text stays sanitized.
fn stderr_of(out: &Output) -> String {
    crate::util::display_safe(String::from_utf8_lossy(&out.stderr).trim(), false)
}

/// Read one child pipe to EOF on its own thread, so a command that writes more
/// than the ~64 KiB pipe buffer cannot wedge itself on a full pipe. The bytes
/// arrive on the returned channel.
fn spawn_reader<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    rx
}

/// Collect a reader thread's bytes, waiting at most 200 ms. On timeout the
/// thread is left to finish on its own (the child is already gone, so its pipe
/// is closed and the read returns); we just stop waiting for it.
fn collect(rx: std::sync::mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
    rx.recv_timeout(Duration::from_millis(200))
        .unwrap_or_default()
}

/// Drive an already-spawned child to completion under [`TMUX_TIMEOUT`],
/// draining stdout and stderr concurrently while polling. A wedged server is
/// killed at the deadline; a child emitting more than a pipe buffer is read
/// without being killed.
fn drive(mut child: std::process::Child) -> Result<Output, String> {
    let stdout_rx = spawn_reader(child.stdout.take());
    let stderr_rx = spawn_reader(child.stderr.take());
    // Bound every round-trip: a wedged server must not hang the caller
    // forever. Poll instead of a blocking `wait_with_output` so the child
    // can be killed at the deadline while the reader threads drain the pipes.
    let deadline = std::time::Instant::now() + TMUX_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                return Err(format!(
                    "tmux timed out after {}s",
                    TMUX_TIMEOUT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                return Err(format!(
                    "cannot wait for tmux: {}",
                    crate::util::display_safe(&e.to_string(), false)
                ));
            }
        }
    };
    Ok(Output {
        status,
        stdout: collect(stdout_rx),
        stderr: collect(stderr_rx),
    })
}

/// Parse the `major.minor` out of a `tmux -V` line such as `tmux 3.8`.
/// `None` when the line does not carry a parseable version.
fn parse_version(raw: &str) -> Option<(u32, u32)> {
    let (major, minor, _) = crate::util::parse_version(raw)?;
    Some((major, minor))
}

/// The tmux `send-keys` name for a non-character key, `None` for a key a
/// terminal cannot express.
fn key_name(key: crate::term::Key) -> Option<String> {
    use crate::term::Key;
    let name = match key {
        Key::Enter => "Enter",
        Key::Esc => "Escape",
        Key::Tab => "Tab",
        Key::BackTab => "BTab",
        Key::Up => "Up",
        Key::Down => "Down",
        Key::Left => "Left",
        Key::Right => "Right",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PPage",
        Key::PageDown => "NPage",
        Key::Backspace => "BSpace",
        Key::Delete => "DC",
        Key::CtrlA => "C-a",
        Key::CtrlC => "C-c",
        Key::CtrlE => "C-e",
        Key::CtrlS => "C-s",
        Key::CtrlU => "C-u",
        Key::CtrlW => "C-w",
        Key::Ctrl(ch) => return Some(format!("C-{}", ch)),
        Key::Char(_) | Key::Unknown => return None,
    };
    Some(name.to_string())
}

impl Tmux {
    pub fn new(socket: &str) -> Self {
        Tmux {
            socket: socket.trim().to_string(),
            version: std::sync::OnceLock::new(),
        }
    }

    /// The server a worker record refers to. An empty socket is the
    /// pre-migration shared server, not the project's current server.
    pub fn for_record(socket: &str) -> Self {
        if socket.trim().is_empty() {
            Tmux::new("default")
        } else {
            Tmux::new(socket)
        }
    }

    fn base(&self) -> Process {
        let mut cmd = Process::new("tmux");
        if !self.socket.is_empty() {
            cmd.arg("-L").arg(&self.socket);
        }
        cmd
    }

    pub fn run<I, S>(&self, args: I) -> Result<Output, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let child = self
            .base()
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                format!(
                    "cannot run tmux: {}",
                    crate::util::display_safe(&e.to_string(), false)
                )
            })?;
        drive(child)
    }

    pub fn available(&self) -> bool {
        self.version_string().is_some()
    }

    /// The raw `-V` output, probed once per handle and cached. `None` when the
    /// binary could not be run or answered a non-zero status, which is exactly
    /// what `available()` reports as "no tmux".
    fn version_string(&self) -> Option<&str> {
        self.version
            .get_or_init(|| {
                self.run(["-V"])
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            })
            .as_deref()
    }

    /// `(major, minor)` of the server, parsed once from `-V`. `None` when the
    /// version could not be read or parsed.
    fn version(&self) -> Option<(u32, u32)> {
        parse_version(self.version_string()?)
    }

    /// Whether `capture-pane -a` (the alternate screen) is worth a fallback
    /// probe on this server. tmux 3.8 returns an empty grid for `-a` on
    /// several full-screen harnesses, so the second fork buys nothing there;
    /// an unknown version keeps the fallback rather than risk a blank read.
    fn alternate_capture_reliable(&self) -> bool {
        self.version().map_or(true, |(major, minor)| !matches!((major, minor), (3, 8)))
    }

    pub fn has_session(&self, name: &str) -> bool {
        let target = format!("={}", name);
        self.run(["has-session", "-t", &target])
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Like `has_session`, but reports transport failures instead of hiding
    /// them as "absent". A dead socket must not make mx mark a live worker as
    /// killed.
    pub fn session_state(&self, name: &str) -> Result<bool, String> {
        let target = format!("={}", name);
        let out = self.run(["has-session", "-t", &target])?;
        if out.status.success() {
            return Ok(true);
        }
        let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if err.contains("can't find session")
            || err.contains("session not found")
            || err.contains("no server running")
            // A reboot clears /tmp, so the socket file is gone and tmux
            // answers `error connecting to <path> (No such file or
            // directory)`. Nothing is listening, so the session is absent and
            // a restart must be allowed to recreate the server.
            || self.socket_is_gone(&out)
        {
            Ok(false)
        } else {
            Err(stderr_of(&out))
        }
    }

    /// True when tmux could not find its socket file at all, which is what a
    /// reboot leaves behind. Any other connect failure - a permission error, a
    /// wedged server - stays a real error.
    fn socket_is_gone(&self, out: &Output) -> bool {
        let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
        err.contains("error connecting to") && err.contains("no such file or directory")
    }

    /// True while the session exists and at least one pane is alive. With
    /// remain-on-exit, the session survives its harness; this is what callers
    /// need to decide whether to send or attach.
    pub fn session_live(&self, name: &str) -> bool {
        let target = format!("={}:", name);
        self.run(["list-panes", "-t", &target, "-F", "#{pane_dead}"])
            .map(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .any(|l| l.trim() == "0")
            })
            .unwrap_or(false)
    }

    pub fn new_session(
        &self,
        name: &str,
        dir: &str,
        command: &str,
        envs: &[(String, String)],
    ) -> Result<(), String> {
        // The scrollback cap must land before the first pane exists: tmux
        // reads `history-limit` when a pane is created, so a later call leaves
        // that pane at the server default (50000 lines, or whatever the
        // user's `~/.tmux.conf` raised it to).
        self.limit_scrollback();
        // Create the session idle first, then configure it and respawn. Passing
        // the harness to new-session races with remain-on-exit: a command that
        // exits immediately destroys the session before options are applied.
        let out = self.run(["new-session", "-d", "-s", name, "-c", dir])?;
        if !out.status.success() {
            return Err(stderr_of(&out));
        }
        let target = format!("={}:", name);
        let session_target = format!("={}", name);
        // One tmux command per variable cost a fork each (twelve forks, ~15 ms
        // apiece, is most of a spawn). tmux separates chained commands with a
        // bare `;` argument, so the whole option and environment setup is a
        // single round trip. A value that is exactly `;` would be read as a
        // separator, so such a value falls back to one call per variable.
        if envs.iter().any(|(k, v)| k == ";" || v == ";") {
            let _ = self.run(["set-option", "-w", "-t", &target, "remain-on-exit", "on"]);
            for (k, v) in envs {
                let out = self.run(["set-environment", "-t", &session_target, k, v])?;
                if !out.status.success() {
                    let _ = self.run(["kill-session", "-t", &session_target]);
                    return Err(format!(
                        "cannot set {}: {}",
                        crate::util::display_safe(k, false),
                        stderr_of(&out)
                    ));
                }
            }
        } else {
            let mut setup: Vec<String> = vec![
                "set-option".to_string(),
                "-w".to_string(),
                "-t".to_string(),
                target.clone(),
                "remain-on-exit".to_string(),
                "on".to_string(),
            ];
            for (k, v) in envs {
                setup.push(";".to_string());
                setup.push("set-environment".to_string());
                setup.push("-t".to_string());
                setup.push(session_target.clone());
                setup.push(k.clone());
                setup.push(v.clone());
            }
            let out = self.run(&setup)?;
            if !out.status.success() {
                let _ = self.run(["kill-session", "-t", &session_target]);
                return Err(format!(
                    "cannot configure session options: {}",
                    crate::util::display_safe(String::from_utf8_lossy(&out.stderr).trim(), false)
                ));
            }
        }
        if !command.trim().is_empty() {
            let out = self.run(["respawn-pane", "-k", "-t", &target, "-c", dir, command])?;
            if !out.status.success() {
                let _ = self.run(["kill-session", "-t", &session_target]);
                return Err(stderr_of(&out));
            }
            // remain-on-exit needs a few milliseconds to take effect, and a
            // harness that fails instantly still shows pane_dead=0 on the very
            // first sample. Observe a short minimum window before trusting a
            // live reading, otherwise a missing binary looks like a success.
            let mut dead = false;
            // A successful `list-panes -t =NAME:` already proves the session
            // outlived its harness, so the closing `has-session` is only
            // needed when every probe in the loop failed.
            let mut observed = false;
            for attempt in 0..2 {
                if let Ok(status) = self.run(["list-panes", "-t", &target, "-F", "#{pane_dead}"]) {
                    if status.status.success() {
                        observed = true;
                        let sample_dead = String::from_utf8_lossy(&status.stdout)
                            .lines()
                            .any(|line| line.trim() == "1");
                        if sample_dead {
                            dead = true;
                            break;
                        }
                    }
                }
                // Sleep *between* the samples, never before the first one: the
                // decisive sample has to land at the end of the window, not
                // both samples at t=0 (a harness that dies at t=50 ms would
                // then read as live).
                if attempt == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
            }
            if dead {
                let output = self.capture(name, 40).unwrap_or_default();
                let _ = self.run(["kill-session", "-t", &session_target]);
                return Err(format!(
                    "harness exited immediately in `{}`{}{}",
                    crate::util::display_safe(name, false),
                    if output.trim().is_empty() { "" } else { ": " },
                    crate::util::sanitize_terminal_text(&output)
                        .lines()
                        .take(4)
                        .collect::<Vec<_>>()
                        .join(" | ")
                ));
            }
            if observed {
                return Ok(());
            }
        }
        if !self.has_session(name) {
            return Err(format!(
                "session `{}` exited immediately (check the harness command)",
                crate::util::display_safe(name, false)
            ));
        }
        Ok(())
    }

    pub fn set_status_hint(&self, session: &str, text: &str) {
        // Session option, not a global one: `-g` would append the hint to the
        // server-wide status-right, leaking it into every session on the
        // server and growing without bound on each spawn.
        // tmux expands `#(...)` and `#[...]` in an option value, and the
        // orchestrator name comes from a config file or a record. Doubling
        // every `#` makes the hint literal text: without this, a name such as
        // `x#(sh -c ...)` runs a shell command on the next status redraw.
        let text = escape_status_text(text);
        let target = format!("={}:", session);
        // Assign, never append: a restart re-sends the hint, and `-a` grew
        // status-right by one fragment per restart for the life of the
        // session.
        let _ = self.run(["set-option", "-t", &target, "status-right", &text]);
    }

    /// Cap the scrollback of new panes on this server, once per handle.
    ///
    /// tmux defaults to 50000 lines per pane and a user `~/.tmux.conf` may
    /// raise it further: at 200x50 a full pane costs 15-68 MB of the server's
    /// resident set, 10-25x what mx can ever display. The dashboard previews
    /// at most `PREVIEW_CAPTURE_LINES` lines, so a far smaller history keeps
    /// everything mx shows. A tmux that rejects the option keeps its default;
    /// the failure is deliberately ignored.
    fn limit_scrollback(&self) {
        // Both options are server-wide, so one process sets them once *per
        // socket*: a process that spawns toward two servers must set them on
        // each, or the second server's panes keep the 50000-line default. The
        // "already set" flag is therefore keyed by socket, not a process-global
        // `Once`. The two `set-option -g` ride a single tmux invocation
        // (commands separated by a bare `;`, the rule `new_session` already
        // uses) instead of two forks.
        static HISTORY_SET: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashSet<String>>,
        > = std::sync::OnceLock::new();
        let set = HISTORY_SET.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
        let mut set = match set.lock() {
            Ok(guard) => guard,
            // A poisoned lock only means a previous holder panicked mid-set;
            // recovering the guard is safe and keeps the flag usable.
            Err(poisoned) => poisoned.into_inner(),
        };
        if !set.insert(self.socket.clone()) {
            return;
        }
        let _ = self.run([
            "set-option",
            "-g",
            "history-limit",
            "2000",
            ";",
            "set-option",
            "-g",
            "status-interval",
            // No periodic status redraw: the dashboard is the UI, and a
            // status line redrawn on a timer is pure work for a session
            // nobody is looking at. `status` itself stays on because the
            // return hint in `status-right` is only visible while attached.
            // `destroy-unattached` is deliberately not set: it kills a
            // session the moment no client is attached, which is every mx
            // worker.
            "0",
        ]);
    }

    pub fn bind_return_key(&self, key: &str, orchestrator: &str) -> Result<(), String> {
        if key.trim().is_empty() || orchestrator.trim().is_empty() {
            return Ok(());
        }
        let target = format!("={}", orchestrator);
        let out = self.run([
            "bind-key",
            "-T",
            "prefix",
            key,
            "switch-client",
            "-t",
            &target,
        ])?;
        if out.status.success() {
            Ok(())
        } else {
            Err(stderr_of(&out))
        }
    }

    pub fn switch_client(&self, session: &str) -> Result<(), String> {
        let target = format!("={}", session);
        let client = self.current_client_tty();
        let out = if let Some(tty) = client {
            self.run(["switch-client", "-c", &tty, "-t", &target])?
        } else {
            self.run(["switch-client", "-t", &target])?
        };
        if out.status.success() {
            Ok(())
        } else {
            Err(stderr_of(&out))
        }
    }

    pub fn attach(&self, session: &str) -> Result<(), String> {
        let target = format!("={}", session);
        let status = self
            .base()
            .args(["attach-session", "-t", &target])
            .status()
            .map_err(|e| {
                format!(
                    "cannot attach to tmux: {}",
                    crate::util::display_safe(&e.to_string(), false)
                )
            })?;
        if status.success() {
            return Ok(());
        }
        // Attaching to a session that ends or is killed returns non-zero. That
        // is a normal way to leave, not an mx failure.
        if !self.has_session(session) {
            return Ok(());
        }
        Err(format!("tmux attach exited with {}", status))
    }

    pub fn kill_session(&self, session: &str) -> Result<(), String> {
        let target = format!("={}", session);
        let out = self.run(["kill-session", "-t", &target])?;
        if out.status.success() || matches!(self.session_state(session), Ok(false)) {
            Ok(())
        } else {
            Err(stderr_of(&out))
        }
    }

    pub fn send_text(&self, session: &str, text: &str) -> Result<(), String> {
        self.type_text(session, text)?;
        // A harness TUI that reads the text and the Enter in the same batch
        // can drop the Enter: the message stays parked in the composer while
        // mx reports success. Measured on codex 0.169: back-to-back text and
        // Enter lost 1 send in 6, and 5 of 13 sends parked over one session;
        // a gap of 50 ms or more never failed. Keep the two in separate
        // reads instead of letting the harness coalesce them.
        if !text.is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.press_enter(session)
    }

    /// Type text into the session's pane without submitting it. A newline in
    /// the payload is pasted as one bracketed block, so a multiline prompt is
    /// not run fragment by fragment.
    pub fn type_text(&self, session: &str, text: &str) -> Result<(), String> {
        // send-keys addresses a pane, so target the session's active pane.
        let target = format!("={}:", session);
        if text.contains('\n') {
            // `send-keys -l` turns each newline into an Enter, which would run
            // a multiline prompt fragment by fragment. Buffer and paste it as
            // one bracketed block instead, then submit once.
            // The buffer name must be unique per call: a single process fans a
            // broadcast out to several threads, and two concurrent multiline
            // sends sharing one name would overwrite each other's buffer and
            // then delete it out from under the other (`paste-buffer -d`),
            // losing or corrupting a message. A per-call counter keeps every
            // paste its own buffer while the `-d` still cleans it up after use.
            static NEXT_BUFFER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = NEXT_BUFFER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let buffer = format!("mx-{}-{}", std::process::id(), seq);
            let mut load = self.base();
            load.args(["load-buffer", "-b", &buffer, "-"]);
            let mut child = load
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| {
                    format!(
                        "cannot run tmux: {}",
                        crate::util::display_safe(&e.to_string(), false)
                    )
                })?;
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                stdin.write_all(text.as_bytes()).map_err(|e| {
                    format!(
                        "cannot write tmux buffer: {}",
                        crate::util::display_safe(&e.to_string(), false)
                    )
                })?;
            }
            let loaded = child.wait_with_output().map_err(|e| {
                format!(
                    "cannot load tmux buffer: {}",
                    crate::util::display_safe(&e.to_string(), false)
                )
            })?;
            if !loaded.status.success() {
                return Err(stderr_of(&loaded));
            }
            let out = self.run(["paste-buffer", "-d", "-p", "-b", &buffer, "-t", &target])?;
            if !out.status.success() {
                let _ = self.run(["delete-buffer", "-b", &buffer]);
                return Err(stderr_of(&out));
            }
        } else if !text.is_empty() {
            let out = self.run(["send-keys", "-t", &target, "-l", "--", text])?;
            if !out.status.success() {
                return Err(stderr_of(&out));
            }
        }
        Ok(())
    }

    /// Best-effort: free-pi warns that modified Enter keys may not work while
    /// tmux has `extended-keys` off. Older tmux servers reject the option, so
    /// the result is deliberately ignored; the harness still gets plain Enter.
    pub fn enable_extended_keys(&self, session: &str) {
        let target = format!("={}:", session);
        let _ = self.run(["set-option", "-w", "-t", &target, "extended-keys", "on"]);
    }

    /// Apply a session's launch options in one tmux round trip: the status
    /// hint, the prefix return-key binding and, for harnesses that need it,
    /// extended keys. Each present command keeps the exact argv its own method
    /// builds; they are chained with a bare `;` argument, the rule
    /// `new_session` uses, so the whole setup is a single fork instead of
    /// three. A value that is exactly `;` would read as a separator, so that
    /// case falls back to the per-command methods. Only the return-key binding
    /// reports failure; the hint and extended keys stay best-effort.
    pub fn configure_session(
        &self,
        session: &str,
        status_hint: Option<&str>,
        return_key: Option<(&str, &str)>,
        extended_keys: bool,
    ) -> Result<(), String> {
        let target = format!("={}:", session);
        let mut commands: Vec<Vec<String>> = Vec::new();
        if let Some(text) = status_hint {
            commands.push(vec![
                "set-option".to_string(),
                "-t".to_string(),
                target.clone(),
                "status-right".to_string(),
                escape_status_text(text),
            ]);
        }
        if let Some((key, orchestrator)) = return_key {
            commands.push(vec![
                "bind-key".to_string(),
                "-T".to_string(),
                "prefix".to_string(),
                key.to_string(),
                "switch-client".to_string(),
                "-t".to_string(),
                format!("={}", orchestrator),
            ]);
        }
        if extended_keys {
            commands.push(vec![
                "set-option".to_string(),
                "-w".to_string(),
                "-t".to_string(),
                target.clone(),
                "extended-keys".to_string(),
                "on".to_string(),
            ]);
        }
        if commands.is_empty() {
            return Ok(());
        }
        // A literal `;` value would be read as a command separator, so keep
        // the per-command calls (and their best-effort error handling) there.
        if commands.iter().flatten().any(|arg| arg == ";") {
            if let Some(text) = status_hint {
                self.set_status_hint(session, text);
            }
            let bound = match return_key {
                Some((key, orchestrator)) => self.bind_return_key(key, orchestrator),
                None => Ok(()),
            };
            if extended_keys {
                self.enable_extended_keys(session);
            }
            return bound;
        }
        let mut argv: Vec<String> = Vec::new();
        for (index, command) in commands.into_iter().enumerate() {
            if index > 0 {
                argv.push(";".to_string());
            }
            argv.extend(command);
        }
        let out = self.run(&argv)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(stderr_of(&out))
        }
    }

    /// Submit whatever is in the session's composer. An empty composer ignores
    /// it, so this is safe as a retry.
    pub fn press_enter(&self, session: &str) -> Result<(), String> {
        let target = format!("={}:", session);
        let out = self.run(["send-keys", "-t", &target, "Enter"])?;
        if !out.status.success() {
            return Err(stderr_of(&out));
        }
        Ok(())
    }

    /// Forward one decoded key to the session's pane, the way a terminal
    /// would. A printable character goes in as literal text (so a layout with
    /// dead keys still sends what the user typed); every other key uses its
    /// tmux name.
    pub fn send_key(&self, session: &str, key: crate::term::Key) -> Result<(), String> {
        use crate::term::Key;
        let target = format!("={}:", session);
        match key {
            Key::Char(ch) => {
                let mut buf = [0u8; 4];
                let text = ch.encode_utf8(&mut buf);
                let out = self.run(["send-keys", "-t", &target, "-l", "--", text])?;
                if !out.status.success() {
                    return Err(stderr_of(&out));
                }
                Ok(())
            }
            Key::Unknown => Ok(()),
            other => {
                let Some(name) = key_name(other) else {
                    return Ok(());
                };
                let out = self.run(["send-keys", "-t", &target, &name])?;
                if !out.status.success() {
                    return Err(stderr_of(&out));
                }
                Ok(())
            }
        }
    }

    pub fn capture(&self, session: &str, lines: usize) -> Result<String, String> {
        // capture-pane addresses a pane, so target the session's active pane.
        let target = format!("={}:", session);
        let start = format!("-{}", lines.max(1));
        // tmux 3.8 returns an empty grid for `capture-pane -a` on several
        // full-screen harnesses, while the plain capture still contains the
        // visible content. Prefer the plain capture and only fall back to -a
        // when the primary screen is blank.
        let plain = self.run(["capture-pane", "-p", "-J", "-t", &target, "-S", &start])?;
        if plain.status.success() {
            let text = String::from_utf8_lossy(&plain.stdout).to_string();
            if text.trim().chars().any(|c| c.is_alphanumeric()) {
                return Ok(text);
            }
        }
        if self.alternate_capture_reliable() {
            let alternate = self.run(["capture-pane", "-p", "-J", "-t", &target, "-a"])?;
            if alternate.status.success() {
                let text = String::from_utf8_lossy(&alternate.stdout).to_string();
                if !text.trim().is_empty() {
                    return Ok(text);
                }
            }
        }
        Ok(String::from_utf8_lossy(&plain.stdout).to_string())
    }

    pub fn sessions(&self) -> Vec<String> {
        let format = "#{session_name}";
        let out = match self.run(["list-sessions", "-F", format]) {
            Ok(o) if o.status.success() => o,
            _ => return Vec::new(),
        };
        let mut sessions = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let name = line.trim().to_string();
            if name.is_empty() {
                continue;
            }
            sessions.push(name);
        }
        sessions
    }

    /// Pane snapshot with transport failures preserved. Collapsing a missing
    /// tmux binary or a broken socket into "no sessions" made callers mark
    /// live workers as exited.
    ///
    /// The liveness columns ride along in the same format string rather than
    /// costing a second `list-panes` per refresh.
    pub fn panes_state(&self) -> Result<Vec<(String, PaneInfo)>, String> {
        let format = "#{session_name}\t#{pane_dead}\t#{pane_current_command}\t#{window_activity}";
        let out = self.run(["list-panes", "-a", "-F", format])?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let lower = err.to_lowercase();
            // A server that is not running has no sessions; that is a real
            // empty snapshot. A socket file a reboot removed is the same
            // thing. Any other failure is an unknown state.
            if lower.contains("no server running")
                || lower.contains("no sessions")
                || self.socket_is_gone(&out)
            {
                return Ok(Vec::new());
            }
            return Err(crate::util::display_safe(err.trim(), false));
        }
        let mut panes = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            // Column order, not `rsplit`: a tmux that omits a trailing column
            // must still yield the session, with `""`/`0` for what is missing.
            let mut columns = line.split('\t');
            let session = columns.next().unwrap_or("").trim();
            if session.is_empty() {
                continue;
            }
            panes.push((
                session.to_string(),
                PaneInfo {
                    dead: columns.next().is_some_and(|s| s.trim() == "1"),
                    command: columns.next().unwrap_or("").to_string(),
                    activity: columns
                        .next()
                        .and_then(|s| s.trim().parse().ok())
                        .unwrap_or(0),
                },
            ));
        }
        Ok(panes)
    }

    pub fn current_session(&self) -> Option<String> {
        let out = self.run(["display-message", "-p", "#S"]).ok()?;
        if !out.status.success() {
            return None;
        }
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if name.is_empty() {
            None
        } else {
            Some(name)
        }
    }

    pub fn current_client_tty(&self) -> Option<String> {
        let out = self.run(["display-message", "-p", "#{client_tty}"]).ok()?;
        if !out.status.success() {
            return None;
        }
        let tty = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if tty.is_empty() {
            None
        } else {
            Some(tty)
        }
    }

    /// Expand one tmux format string for a pane, e.g. `#{session_name}`.
    ///
    /// Every tmux call goes through this module, so identity lookups that need
    /// a specific pane target this instead of spawning `tmux` by hand. Returns
    /// `None` on a transport error or an empty answer, which callers treat as
    /// "no answer" rather than a failure.
    pub fn display_message(&self, pane: &str, format: &str) -> Option<String> {
        let out = self
            .run(["display-message", "-p", "-t", pane, format])
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    /// Every pane of every session on this server as `(tty, session name)`.
    ///
    /// Identity resolution needs the pane's controlling terminal: a worker can
    /// unset `TMUX_PANE` and `MX_AGENT`, but `/proc/self/stat` still names the
    /// tty its harness was started on, and this query maps that tty back to
    /// the session (and so to the worker record).
    pub fn pane_ttys(&self) -> Option<Vec<(String, String)>> {
        let out = self
            .run(["list-panes", "-a", "-F", "#{pane_tty} #{session_name}"])
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|line| {
                    let (tty, session) = line.split_once(' ')?;
                    Some((tty.trim().to_string(), session.trim().to_string()))
                })
                .collect(),
        )
    }
}

/// The tmux side of the seam. Every method forwards to the inherent
/// implementation above, so there is exactly one place that builds argv.
impl crate::backend::Backend for Tmux {
    fn socket(&self) -> &str {
        &self.socket
    }

    fn available(&self) -> bool {
        Tmux::available(self)
    }

    fn has_session(&self, name: &str) -> bool {
        Tmux::has_session(self, name)
    }

    fn session_state(&self, name: &str) -> Result<bool, String> {
        Tmux::session_state(self, name)
    }

    fn session_live(&self, name: &str) -> bool {
        Tmux::session_live(self, name)
    }

    fn new_session(
        &self,
        name: &str,
        dir: &str,
        command: &str,
        envs: &[(String, String)],
    ) -> Result<(), String> {
        Tmux::new_session(self, name, dir, command, envs)
    }

    fn kill_session(&self, session: &str) -> Result<(), String> {
        Tmux::kill_session(self, session)
    }

    fn sessions(&self) -> Vec<String> {
        Tmux::sessions(self)
    }

    fn panes_state(&self) -> Result<Vec<(String, PaneInfo)>, String> {
        Tmux::panes_state(self)
    }

    fn pane_ttys(&self) -> Option<Vec<(String, String)>> {
        Tmux::pane_ttys(self)
    }

    fn capture(&self, session: &str, lines: usize) -> Result<String, String> {
        Tmux::capture(self, session, lines)
    }

    fn send_text(&self, session: &str, text: &str) -> Result<(), String> {
        Tmux::send_text(self, session, text)
    }

    fn type_text(&self, session: &str, text: &str) -> Result<(), String> {
        Tmux::type_text(self, session, text)
    }

    fn press_enter(&self, session: &str) -> Result<(), String> {
        Tmux::press_enter(self, session)
    }

    fn send_key(&self, session: &str, key: crate::term::Key) -> Result<(), String> {
        Tmux::send_key(self, session, key)
    }

    fn enable_extended_keys(&self, session: &str) {
        Tmux::enable_extended_keys(self, session)
    }

    fn attach(&self, session: &str) -> Result<(), String> {
        Tmux::attach(self, session)
    }

    fn switch_client(&self, session: &str) -> Result<(), String> {
        Tmux::switch_client(self, session)
    }

    fn current_session(&self) -> Option<String> {
        Tmux::current_session(self)
    }

    fn current_client_tty(&self) -> Option<String> {
        Tmux::current_client_tty(self)
    }

    fn set_status_hint(&self, session: &str, text: &str) {
        Tmux::set_status_hint(self, session, text)
    }

    fn bind_return_key(&self, key: &str, orchestrator: &str) -> Result<(), String> {
        Tmux::bind_return_key(self, key, orchestrator)
    }

    fn display_message(&self, pane: &str, format: &str) -> Option<String> {
        Tmux::display_message(self, pane, format)
    }
}

/// Make a status-right fragment literal.
///
/// tmux expands `#(...)` (a shell command) and `#[...]` (style) in an option
/// value. The hint embeds an orchestrator name that comes from a config file
/// or a record, so doubling every `#` is what stops a crafted name from
/// running a command on the next status redraw.
pub fn escape_status_text(text: &str) -> String {
    crate::util::display_safe(text, false).replace('#', "##")
}

pub fn inside_tmux() -> bool {
    env::var_os("TMUX").map(|v| !v.is_empty()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::{drive, escape_status_text, key_name};
    use crate::term::Key;

    #[test]
    fn large_output_is_drained_without_killing_the_child() {
        // 200 KiB is well past the ~64 KiB pipe buffer: a post-exit drain would
        // block the child on a full pipe and the deadline would kill it.
        let child = std::process::Command::new("sh")
            .arg("-c")
            .arg("head -c 204800 /dev/zero; echo done 1>&2")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = drive(child).expect("large output must not time out");
        assert!(out.status.success(), "child was killed: {out:?}");
        assert_eq!(out.stdout.len(), 204800, "stdout was truncated");
        assert_eq!(out.stderr, &b"done\n"[..], "stderr was truncated");
    }

    #[test]
    fn status_text_cannot_expand_tmux_format() {
        let out = escape_status_text("mx | returns to x#(touch /tmp/pwned) #[fg=red]\x1b[2J");
        assert!(out.contains("##("), "{out}");
        assert!(!out.contains("x#("), "unescaped #( survived: {out}");
        assert!(out.contains("##[fg=red]"), "{out}");
        assert!(!out.contains('\x1b'), "control character survived: {out:?}");
    }

    #[test]
    fn keys_map_to_the_tmux_names_a_terminal_sends() {
        assert_eq!(key_name(Key::Enter).as_deref(), Some("Enter"));
        assert_eq!(key_name(Key::PageUp).as_deref(), Some("PPage"));
        assert_eq!(key_name(Key::PageDown).as_deref(), Some("NPage"));
        assert_eq!(key_name(Key::Backspace).as_deref(), Some("BSpace"));
        assert_eq!(key_name(Key::BackTab).as_deref(), Some("BTab"));
        assert_eq!(key_name(Key::CtrlC).as_deref(), Some("C-c"));
        assert_eq!(key_name(Key::Ctrl('x')).as_deref(), Some("C-x"));
        // Printable characters travel as literal text, not as a key name.
        assert_eq!(key_name(Key::Char('a')), None);
        assert_eq!(key_name(Key::Unknown), None);
    }
}
