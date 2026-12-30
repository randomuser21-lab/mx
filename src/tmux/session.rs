use std::path::{Path, PathBuf};

use super::escape_status_text;
use super::launch;
use super::run::{stderr_of, tmux_error};
use super::{Tmux, PLACEHOLDER};

/// One tmux session-name check, shared by every caller that builds an
/// exact-match target (`=name`, `=name:`) from untrusted text. Valid names
/// are non-empty and carry no tmux separator or wildcard (`: . , % ;` are
/// targets, windows, format separators or escapes), no space and no control
/// character; project slugs (`[A-Za-z0-9-]`) always pass. This validates the
/// NAME only: a full target (`=name:`) and a pane id (`%N`) are legitimate
/// targets of their own and never reach this.
pub(super) fn valid_session_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| matches!(c, ':' | '.' | ',' | '%' | ';' | ' ') || c.is_control())
}

/// Escape a `;` in a tmux key token (`bind-key` key, `send-keys` key name)
/// as `\;`: a bare `;` is the command separator, and even `C-;` is split
/// into the unknown key `C-`. Shared by `return_key_argv` and `send_key`.
pub(super) fn escape_return_key(key: &str) -> String {
    key.replace(';', "\\;")
}

impl Tmux {
    /// Boolean session probe, retained only where "error = absent" is the
    /// intended semantics (TM-03). That is the spawn collision pre-checks
    /// (`worker/spawn.rs`, `worker/team_spawn.rs`): a failed probe there must
    /// not be read as "name taken", and `new-session` right after it surfaces
    /// the real transport or duplicate-session error. The capture/read guards
    /// (`commands/capture.rs`, `commands/lifecycle.rs` `back`) are outside this
    /// module's perimeter and are not migrated
    /// yet: their refusal decision is unchanged by a transport failure, only
    /// the diagnostic text is less precise. Every decision where mistaking a
    /// dead server for an absent session changes the outcome - kill, restart,
    /// restore, the closing checks of `new_session` and `attach` - goes
    /// through [`Tmux::session_state`] instead.
    pub(crate) fn has_session(&self, name: &str) -> bool {
        matches!(self.session_state(name), Ok(true))
    }

    /// Like `has_session`, but reports transport failures instead of hiding
    /// them as "absent". A dead socket must not make mx mark a live worker as
    /// killed.
    pub(crate) fn session_state(&self, name: &str) -> Result<bool, String> {
        // One validated builder for every exact-match target: a record name
        // carrying `:` used to reach tmux as `=a:0` (window `0` of session
        // `a`) instead of being refused.
        let target = Self::session_target(name)?;
        let out = self.run(["has-session", "-t", &target])?;
        Self::classify_session_probe(out.status.success(), &stderr_of(&out))
    }

    /// Classify one `has-session` result. `err` is the already-sanitized
    /// stderr (`stderr_of`): a recognized "no such session / no server"
    /// answer is a real `Ok(false)`, anything else is a transport failure
    /// the caller must not read as absent. The fake tmux's dead-server knob
    /// (`MX_FAKE_TMUX_FAIL`, "error connecting to server") lands in the
    /// `Err` arm while its absent-session answer ("can't find session") is
    /// `Ok(false)` - the distinction the kill path is pinned on.
    fn classify_session_probe(success: bool, err: &str) -> Result<bool, String> {
        if success {
            return Ok(true);
        }
        if Self::session_absent_text(&err.to_lowercase()) {
            Ok(false)
        } else {
            Err(err.to_string())
        }
    }

    /// True when a probed target is genuinely absent: the session is not
    /// there, or no server is listening to hold it. A reboot clears /tmp, so
    /// the socket file is gone and tmux answers `error connecting to <path>
    /// (No such file or directory)`; nothing is listening, so the session is
    /// absent and a restart must be allowed to recreate the server.
    pub(super) fn session_absent_text(lower: &str) -> bool {
        lower.contains("can't find session")
            || lower.contains("session not found")
            || lower.contains("no server running")
            || lower.contains("no sessions")
            || lower.contains("connection refused")
            || Self::socket_gone_text(lower)
    }

    /// True when a whole-server listing legitimately found nothing: no
    /// server running, no sessions on it, a socket file a reboot removed,
    /// or the connection the server would have answered refused (the fake
    /// tmux's dead-server answer, and a real one while tmux restarts).
    /// Any other listing failure stays an unknown state, never an empty
    /// snapshot.
    pub(super) fn server_absent_text(lower: &str) -> bool {
        lower.contains("no server running")
            || lower.contains("no sessions")
            || lower.contains("connection refused")
            || Self::socket_gone_text(lower)
    }

    /// True when tmux could not find its socket file at all, which is what a
    /// reboot leaves behind. Any other connect failure - a permission error, a
    /// wedged server - stays a real error.
    fn socket_gone_text(lower: &str) -> bool {
        lower.contains("error connecting to") && lower.contains("no such file or directory")
    }

    /// True while the session exists and at least one pane is alive. With
    /// remain-on-exit, the session survives its harness; this is what callers
    /// need to decide whether to send or attach.
    ///
    /// Best-effort (TM-03): a transport failure refuses the send or attach
    /// exactly like a dead pane does, so the decision - do not act - is the
    /// same either way; only the error text would improve. Classification is
    /// inlined from the old `session_live_state` (no external caller of the
    /// `Result` form was left): success answers whether any pane is alive, a
    /// recognized absent session/server or pane is a real `false`, and any
    /// other failure stays `false` rather than being read as a dead pane.
    pub(crate) fn session_live(&self, name: &str) -> bool {
        // Same rule as `capture`/`send-keys`: a name that cannot address a
        // session is not a live one.
        let Ok(target) = Self::pane_target(name) else {
            return false;
        };
        let Ok(out) = self.run(["list-panes", "-t", &target, "-F", "#{pane_dead}"]) else {
            return false;
        };
        Self::classify_live_probe(
            out.status.success(),
            &String::from_utf8_lossy(&out.stdout),
            &stderr_of(&out),
        ) == Ok(true)
    }

    /// Classify one `list-panes -F #{pane_dead}` result: success answers
    /// whether any pane is alive, a recognized absent session/server is
    /// `Ok(false)`, and any other failure is an `Err` the caller must not
    /// read as a dead pane. A successful probe with no answer at all is an
    /// unknown state (`Err`), never a verdict.
    fn classify_live_probe(success: bool, stdout: &str, err: &str) -> Result<bool, String> {
        if success {
            let mut saw_any = false;
            for line in stdout.lines() {
                let l = line.trim();
                if l.is_empty() {
                    continue;
                }
                saw_any = true;
                if l == "0" {
                    return Ok(true);
                }
            }
            return if saw_any {
                Ok(false)
            } else {
                Err("tmux list-panes answered nothing".to_string())
            };
        }
        let lower = err.to_lowercase();
        if Self::session_absent_text(&lower) || lower.contains("can't find pane") {
            Ok(false)
        } else {
            Err(err.to_string())
        }
    }

    /// Create `name` and start `command` in it. `script_dir` receives the
    /// launch script of a command too long for a tmux request.
    ///
    /// On an error nothing is left running: a session created here is closed
    /// again. One that `new-session` refused is not touched, because a
    /// "duplicate session" belongs to someone else.
    pub(crate) fn new_session(
        &self,
        name: &str,
        dir: &str,
        command: &str,
        envs: &[(String, String)],
        script_dir: &Path,
    ) -> Result<(), String> {
        let session_tgt = Self::session_target(name)?;
        launch::check_launch_size(command, envs)?;
        let dir = launch::start_directory(dir);
        // Create the session idle first, then configure it and respawn. Passing
        // the harness to new-session races with remain-on-exit: a command that
        // exits immediately destroys the session before options are applied.
        // The placeholder is inert, never a shell: if mx dies before the
        // respawn, a message sent to this pane must not run as a command. It
        // ends by itself, so such a worker then reads as exited.
        let mut create = self.limit_scrollback();
        create.extend(
            [
                "new-session",
                "-d",
                "-s",
                name,
                "-c",
                &dir,
                PLACEHOLDER,
                "60",
            ]
            .map(str::to_string),
        );
        let out = self.run(&create)?;
        if !out.status.success() {
            return Err(tmux_error("new-session", &out));
        }
        let mut script = None;
        let launched = self.launch_in_session(name, &dir, command, envs, script_dir, &mut script);
        if launched.is_err() {
            self.cleanup_quietly("kill-session", ["kill-session", "-t", &session_tgt]);
            if let Some(script) = script {
                let _ = std::fs::remove_file(script);
            }
        }
        launched
    }

    /// The part of [`Tmux::new_session`] that runs once the session exists.
    fn launch_in_session(
        &self,
        name: &str,
        dir: &str,
        command: &str,
        envs: &[(String, String)],
        script_dir: &Path,
        script: &mut Option<PathBuf>,
    ) -> Result<(), String> {
        let target = Self::pane_target(name)?;
        // One tmux command per variable cost a fork each (twelve forks, ~15 ms
        // apiece, is most of a spawn). tmux separates chained commands with a
        // bare `;` argument, so the whole option and environment setup is a
        // single round trip. A key or value ending in `;` - exactly `;` is the
        // school case - must reach the parser as data, not syntax:
        // `escape_trailing_semicolon` sends it as `\;`, which tmux stores as
        // a literal `;` in chained and single invocations alike (probed on
        // tmux 3.8). The old per-variable fallback sent the bare `;` and tmux
        // rejected the call ("no value specified"), failing the spawn.
        let session_tgt = Self::session_target(name)?;
        let setup_argv = |envs: &[&(String, String)]| {
            let mut setup: Vec<String> =
                ["set-option", "-w", "-t", &target, "remain-on-exit", "on"]
                    .map(str::to_string)
                    .to_vec();
            for (k, v) in envs {
                setup.push(";".to_string());
                setup.push("set-environment".to_string());
                setup.push("-t".to_string());
                setup.push(session_tgt.clone());
                setup.push(Self::escape_trailing_semicolon(k));
                setup.push(Self::escape_trailing_semicolon(v));
            }
            setup
        };
        let all: Vec<&(String, String)> = envs.iter().collect();
        let fits = launch::fits_request(&setup_argv(&all));
        let (session_envs, script_envs): (Vec<_>, Vec<_>) = envs
            .iter()
            .partition(|(_, value)| fits || value.len() <= launch::MAX_SESSION_ENV_VALUE);
        let out = self.run(setup_argv(&session_envs))?;
        if !out.status.success() {
            return Err(format!(
                "cannot configure session options: {}",
                crate::util::display_safe(String::from_utf8_lossy(&out.stderr).trim(), false)
            ));
        }
        if !command.trim().is_empty() {
            // `/bin/sh -c` as separate arguments: tmux hands a single argument
            // to the user's `default-shell`, and fish does not read the POSIX
            // quoting the command is built with.
            let respawn = |tail: &[&str]| {
                let mut argv: Vec<String> =
                    ["respawn-pane", "-k", "-t", &target, "-c", dir, "/bin/sh"]
                        .map(str::to_string)
                        .to_vec();
                argv.extend(tail.iter().map(ToString::to_string));
                argv
            };
            let mut argv = respawn(&["-c", &Self::escape_trailing_semicolon(command)]);
            if !script_envs.is_empty() || !launch::fits_request(&argv) {
                let path = launch::write_script(script_dir, name, command, &script_envs)?;
                argv = respawn(&[&path.to_string_lossy()]);
                *script = Some(path);
            }
            let out = self.run(&argv)?;
            if !out.status.success() {
                return Err(tmux_error("respawn-pane", &out));
            }
            // remain-on-exit needs a few milliseconds to take effect, and a
            // harness that fails instantly still shows pane_dead=0 on the very
            // first sample. Observe a short minimum window before trusting a
            // live reading, otherwise a missing binary looks like a success.
            // A probe that fails to run at all is an unknown state, never a
            // live reading: two failed probes fall through to the
            // `has-session` check below instead of reporting `running`.
            let mut dead = false;
            let mut observed = false;
            for attempt in 0..2 {
                if let Ok(status) = self.run(["list-panes", "-t", &target, "-F", "#{pane_dead}"]) {
                    if let Ok(live) = Self::classify_live_probe(
                        status.status.success(),
                        &String::from_utf8_lossy(&status.stdout),
                        &stderr_of(&status),
                    ) {
                        observed = true;
                        if !live {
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
                let output = self.capture(name, 40).unwrap_or_else(|e| {
                    crate::log::warning("capture", &format!("final pane capture failed: {e}"));
                    String::new()
                });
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
        // TM-03: a transport failure here is not proof the harness exited.
        // `session_state` distinguishes a genuinely absent session (the
        // harness died with its session) from a server mx cannot reach, and
        // only the former is reported as an immediate exit. `Ok(true)` is the
        // session existing at all; the liveness of the panes was already
        // decided by the probes above.
        match self.session_state(name) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "session `{}` exited immediately (check the harness command)",
                crate::util::display_safe(name, false)
            )),
            Err(e) => Err(format!(
                "cannot check tmux session `{}`: {}",
                crate::util::display_safe(name, false),
                crate::util::display_safe(&e, false)
            )),
        }
    }

    /// Cap the scrollback of new panes on this server.
    ///
    /// tmux defaults to 50000 lines per pane and a user `~/.tmux.conf` may
    /// raise it further: at 200x50 a full pane costs 15-68 MB of the server's
    /// resident set, 10-25x what mx can ever display. The dashboard previews
    /// at most `PREVIEW_CAPTURE_LINES` lines, so a far smaller history keeps
    /// everything mx shows. A tmux that rejects the option keeps its default;
    /// the spawn still proceeds, but the failure is logged, not silent.
    ///
    /// Both options are server-wide, so this runs on *every* spawn instead of
    /// once per socket. A per-socket "already set" flag outlives the server it
    /// describes: a server that dies (all workers killed) and respawns inside
    /// the same process would otherwise keep the 50000-line default. The cost
    /// is one extra `set-option -g` fork per spawn (~15 ms) on a path that is
    /// not hot; correctness across a respawn is worth it. The two `set-option
    /// -g` ride a single tmux invocation (commands separated by a bare `;`, the
    /// rule `new_session` already uses) instead of two forks.
    ///
    /// The options must land before the first pane exists: tmux reads
    /// `history-limit` when a pane is created, so a later call leaves that pane
    /// at the server default. `set-option` alone does not start a server, so
    /// when none is running the commands come back to be chained in front of
    /// the `new-session` that starts it; otherwise the result is empty.
    fn limit_scrollback(&self) -> Vec<String> {
        let options = [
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
        ];
        // `run` only errors on the transport; an option tmux refuses comes
        // back as a non-zero `Output`, which `set-option` rejects land in.
        match self.run(options) {
            Err(e) => crate::log::warning("tmux", &e),
            Ok(out) if !out.status.success() => {
                if Self::server_absent_text(&stderr_of(&out).to_lowercase()) {
                    return options
                        .iter()
                        .chain(&[";"])
                        .map(ToString::to_string)
                        .collect();
                }
                crate::log::warning("tmux", &tmux_error("set-option", &out));
            }
            Ok(_) => {}
        }
        Vec::new()
    }

    /// A best-effort cleanup tmux call: a failure is logged, never fatal.
    /// `let _ =` dropped the error on the floor; a session or buffer that
    /// survived a cleanup is exactly the residue an operator needs to know
    /// about.
    fn cleanup_quietly<I, S>(&self, op: &str, args: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        if let Err(e) = self.run(args) {
            crate::log::warning("tmux", &format!("{op} failed: {e}"));
        }
    }

    /// Escape a trailing `;` in a tmux command word so the parser stores it
    /// as data. Probed on tmux 3.8: a bare `;` argv element is a command
    /// separator even in a single invocation (`set-option ... status-right
    /// ';'` fails "empty value"), and any word *ending* in `;` loses that
    /// last character to the separator (`x;` stores `x`, a hint ending in
    /// ` ;` is truncated). `\;` at the end stores a literal `;` in single
    /// and chained invocations alike, and a following bare `;` still
    /// separates commands. A `;` anywhere else in the word is already
    /// literal data (`a;b`, `a; b` store verbatim), so only the final
    /// character is escaped - escaping every `;` would store stray
    /// backslashes mid-word.
    ///
    /// A trailing backslash (`--task 'write \'`) needs no doubling: tmux's
    /// argv unescaper turns a word ending in `;` into `prefix\<BS>;` ->
    /// `prefix` + `;` by flipping that last character, so the inserted `\`
    /// is consumed by the same rule whatever precedes it (`a\` stays `a\`,
    /// `a\;` stays `a\;` - probed on tmux 3.8, `cmd_parse_from_arguments`).
    /// Doubling would instead corrupt a value that already ends in a
    /// backslash.
    pub(super) fn escape_trailing_semicolon(value: &str) -> String {
        match value.strip_suffix(';') {
            Some(prefix) => format!("{prefix}\\;"),
            None => value.to_string(),
        }
    }

    /// Validate a session NAME before an exact-match target is built from
    /// it, so a hostile record name can never split a target or address a
    /// window instead of a session. Returns the error text for the caller.
    pub(super) fn checked_session_name(name: &str) -> Result<(), String> {
        if valid_session_name(name) {
            Ok(())
        } else {
            Err(format!(
                "invalid tmux session name `{}` (must be non-empty without : . , %% ; or control characters)",
                crate::util::display_safe(name, false)
            ))
        }
    }

    /// The exact-match session target (`=name`) of a session name, with the
    /// name validated first.
    ///
    /// This and [`Tmux::pane_target`] are the only places the `=` forms are
    /// built. A name carrying `: . , % ; `, a space or a control character
    /// splits the target or redirects it to another window or session (a
    /// record edited to `mx-a:0` reached `tmux -t =a:0` and probed window `0`
    /// of `a`), so the check happens here once and every caller inherits it.
    /// The target itself (`=name`) is legitimate; only the NAME is checked.
    pub(super) fn session_target(name: &str) -> Result<String, String> {
        Self::checked_session_name(name)?;
        Ok(format!("={name}"))
    }

    /// The exact-match active-pane target (`=name:`) of a session name, with
    /// the name validated first. Pair of [`Tmux::session_target`]: same
    /// check, same error text, the form the pane-addressing commands
    /// (`capture-pane`, `send-keys`, `list-panes`, `respawn-pane`,
    /// `set-option -w/-t`) need.
    pub(super) fn pane_target(name: &str) -> Result<String, String> {
        Self::checked_session_name(name)?;
        Ok(format!("={name}:"))
    }

    /// The value to store in `@mx_return`. The binding fires
    /// `run-shell "tmux switch-client -t =#{@mx_return}"`: tmux expands the
    /// option into that string and hands it to `/bin/sh -c`, so a stored
    /// `evil;touch pwned;#` used to become two shell commands (probed on
    /// tmux 3.8: the marker file was created). Storing the shell-quoted
    /// name makes the expansion a single literal shell word whatever the
    /// name carries (`;`, `#`, spaces, quotes, `$(...)`); a plain safe
    /// name such as `work` quotes to itself, so ordinary sessions are
    /// untouched.
    fn return_target_value(orchestrator: &str) -> String {
        if orchestrator.is_empty() {
            String::new()
        } else {
            crate::util::shell_quote(orchestrator)
        }
    }

    /// The `bind-key` argv that makes the prefix key jump to the pressing
    /// session's own `@mx_return` target. `run-shell` expands `#{@mx_return}`
    /// at press time (a `switch-client -t` argument does not), and the child
    /// inherits `TMUX`, so bare `tmux` reaches the right server.
    ///
    /// `--` goes *after* `-T prefix`, not before it: tmux ends option parsing
    /// at `--`, so `bind-key -- -T prefix O …` binds a key literally named
    /// `-T` and fails with "unknown key: -T" — which is exactly what every
    /// spawn on tmux 3.5a reported while the return key silently did nothing.
    /// A key whose trouble is `;` is escaped by `escape_return_key`, which
    /// `--` does not cover.
    fn return_key_argv(key: &str) -> Vec<String> {
        vec![
            "bind-key".to_string(),
            "-T".to_string(),
            "prefix".to_string(),
            "--".to_string(),
            escape_return_key(key),
            "run-shell".to_string(),
            "tmux switch-client -t =#{@mx_return}".to_string(),
        ]
    }

    /// Record one session's return target (best effort). The session name
    /// was already validated by this module's exact-match builders; a failed
    /// call costs only the return hint and is logged, not silent.
    fn set_return_target(&self, session: &str, orchestrator: &str) {
        let target = match Self::pane_target(session) {
            Ok(target) => target,
            Err(e) => {
                crate::log::warning("tmux", &e);
                return;
            }
        };
        let value = Self::return_target_value(orchestrator);
        if let Err(e) = self.run(["set-option", "-t", &target, "@mx_return", &value]) {
            crate::log::warning("tmux", &e);
        }
    }

    pub(crate) fn bind_return_key(&self, key: &str, orchestrator: &str) -> Result<(), String> {
        if key.trim().is_empty() || orchestrator.trim().is_empty() {
            return Ok(());
        }
        // tmux key tables are server-global: a plain `bind-key ... switch-client
        // -t =ORCH` would be overwritten by the next spawn and retarget every
        // session on the server. The binding is therefore identical everywhere
        // and reads the pressing session's own `@mx_return` (see
        // `return_key_argv`); each session's target is set separately.
        // Recording the target on *this* session is best-effort, and only done
        // from a client of this server: without one tmux answers `#S` with an
        // arbitrary session. The prefix jump then keeps its previous target
        // until the next successful recording.
        if self.holds_client() {
            if let Some(current) = self.current_session() {
                self.set_return_target(&current, orchestrator);
            }
        }
        let out = self.run(Self::return_key_argv(key))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(tmux_error("bind-key", &out))
        }
    }

    pub(crate) fn switch_client(&self, session: &str) -> Result<(), String> {
        let target = Self::session_target(session)?;
        let client = self.current_client_tty();
        let out = if let Some(tty) = client {
            self.run(["switch-client", "-c", &tty, "-t", &target])?
        } else {
            self.run(["switch-client", "-t", &target])?
        };
        if out.status.success() {
            Ok(())
        } else {
            Err(tmux_error("switch-client", &out))
        }
    }

    pub(crate) fn attach(&self, session: &str) -> Result<(), String> {
        let target = Self::session_target(session)?;
        // `.output()` instead of `.status()`: stderr is where tmux explains
        // a refused attach ("can't find session", a server gone mid-attach),
        // and the old form dropped it, leaving a bare exit code.
        let out = self
            .base()
            // tmux refuses to attach from inside another tmux while `TMUX` is
            // set. Callers attach only to a server that is not the client's
            // (see `holds_client`), where nesting is what the user asked for.
            .env_remove("TMUX")
            .args(["attach-session", "-t", &target])
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| {
                format!(
                    "cannot attach to tmux: {}",
                    crate::util::display_safe(&e.to_string(), false)
                )
            })?;
        if out.status.success() {
            return Ok(());
        }
        // Attaching to a session that ends or is killed returns non-zero. That
        // is a normal way to leave, not an mx failure - but only when the
        // session is genuinely gone. TM-03: `session_state` keeps a dead
        // server from masquerading as that normal leave.
        match self.session_state(session) {
            Ok(false) => Ok(()),
            Ok(true) => Err(format!(
                "tmux attach exited with {}: {}",
                out.status,
                tmux_error("attach-session", &out)
            )),
            Err(e) => Err(format!(
                "tmux attach exited with {}; cannot check tmux session `{}`: {}",
                out.status,
                crate::util::display_safe(session, false),
                crate::util::display_safe(&e, false)
            )),
        }
    }

    pub(crate) fn kill_session(&self, session: &str) -> Result<(), String> {
        let target = Self::session_target(session)?;
        let out = self.run(["kill-session", "-t", &target])?;
        if out.status.success() || matches!(self.session_state(session), Ok(false)) {
            Ok(())
        } else {
            Err(tmux_error("kill-session", &out))
        }
    }

    /// Apply a session's launch options in one tmux round trip: the status
    /// hint, the prefix return-key binding and, for harnesses that need it,
    /// extended keys. The commands are chained with a bare `;` argument, the
    /// rule `new_session` uses, so the whole setup is a single fork instead of
    /// three. A failure is reported to the caller as before (its warning
    /// names the return-key binding, the one failure worth surfacing).
    ///
    /// Literal `;` handling (TM-03, coherent with TM-01): config loading
    /// refuses a `return_key` containing `;` outright, and an orchestrator
    /// named exactly `;` (quoted TOML) is data, never syntax. Each chained
    /// word therefore encodes it for its own context:
    ///
    /// - the `status-right` value goes through
    ///   `escape_trailing_semicolon`, so a hint that is exactly `;`, or one
    ///   ending in ` ;` because the orchestrator is named `;`, stores the
    ///   semicolon instead of losing it to the parser. The old fallback
    ///   re-sent the bare `;` in single calls, which tmux rejects the same
    ///   way ("empty value", probed on tmux 3.8), so it never worked.
    /// - the `@mx_return` value stays shell-quoted (`;` stores as `';'`):
    ///   it is later expanded into a `run-shell` `/bin/sh -c` string, so it
    ///   must remain one quoted shell word - neither a bare tmux separator
    ///   nor a raw `;` the shell would split on.
    /// - the binding key goes through `escape_return_key` (`;` as `\;`),
    ///   defense in depth for callers that bypass config normalization.
    pub(crate) fn configure_session(
        &self,
        session: &str,
        status_hint: Option<&str>,
        return_key: Option<(&str, &str)>,
        extended_keys: bool,
    ) -> Result<(), String> {
        let argv = Self::configure_session_argv(session, status_hint, return_key, extended_keys)?;
        if argv.is_empty() {
            return Ok(());
        }
        let out = self.run(&argv)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(tmux_error("configure session", &out))
        }
    }

    /// The chained argv `configure_session` runs, built without a tmux
    /// round trip so the exact words - separators included - are unit
    /// testable. The session name goes through [`Tmux::pane_target`], so an
    /// unusable one is refused here instead of becoming a `-t` argument. Session option, not global: `-g` would append the hint to
    /// the server-wide `status-right`, leaking it into every session and
    /// growing without bound on each spawn; assignment (never `-a`) keeps a
    /// restart from growing it by one fragment per spawn either.
    fn configure_session_argv(
        session: &str,
        status_hint: Option<&str>,
        return_key: Option<(&str, &str)>,
        extended_keys: bool,
    ) -> Result<Vec<String>, String> {
        let target = Self::pane_target(session)?;
        let mut commands: Vec<Vec<String>> = Vec::new();
        if let Some(text) = status_hint {
            commands.push(vec![
                "set-option".to_string(),
                "-t".to_string(),
                target.clone(),
                "status-right".to_string(),
                Self::escape_trailing_semicolon(&escape_status_text(text)),
            ]);
        }
        if let Some((key, orchestrator)) = return_key {
            // Per-session target first, then the shared binding that reads it.
            commands.push(vec![
                "set-option".to_string(),
                "-t".to_string(),
                target.clone(),
                "@mx_return".to_string(),
                Self::return_target_value(orchestrator),
            ]);
            commands.push(Self::return_key_argv(key));
        }
        if extended_keys {
            commands.push(vec![
                "set-option".to_string(),
                "-w".to_string(),
                "-t".to_string(),
                target,
                "extended-keys".to_string(),
                "on".to_string(),
            ]);
        }
        let mut argv: Vec<String> = Vec::new();
        for (index, command) in commands.into_iter().enumerate() {
            if index > 0 {
                argv.push(";".to_string());
            }
            argv.extend(command);
        }
        Ok(argv)
    }
}

#[cfg(test)]
mod tests {
    use super::escape_return_key;
    use super::Tmux;

    #[test]
    fn return_key_argv_leaves_an_ordinary_key_untouched() {
        assert_eq!(
            Tmux::return_key_argv("O"),
            [
                "bind-key",
                "-T",
                "prefix",
                "--",
                "O",
                "run-shell",
                "tmux switch-client -t =#{@mx_return}",
            ]
        );
        assert_eq!(escape_return_key("C-o"), "C-o");
    }

    /// TM-01 (BASE-02 probe, tmux 3.8): a bare `;` key token is a tmux
    /// command separator, so it must reach `bind-key` escaped as `\;`
    /// (and as `C-\;` inside a modified key), never as a bare `;` element.
    #[test]
    fn return_key_argv_escapes_the_tmux_command_separator() {
        assert_eq!(escape_return_key(";"), "\\;");
        assert_eq!(escape_return_key("C-;"), "C-\\;");
        let argv = Tmux::return_key_argv(";");
        // `--` follows `-T prefix`: before it, tmux would bind a key named
        // `-T` ("unknown key: -T" on 3.5a) and the return key never worked.
        assert_eq!(argv[3], "--", "the key must sit after an end-of-options");
        assert_eq!(argv[4], "\\;");
        assert!(
            !argv.iter().any(|arg| arg == ";"),
            "a bare separator survived: {argv:?}"
        );
    }

    /// A `return_key` starting with `-` must not shift into bind-key's
    /// flags: the argv carries `--` before the key. It sits after `-T prefix`
    /// because `--` ends option parsing for tmux too, and a `-T` on the far
    /// side of it becomes the key name.
    #[test]
    fn return_key_argv_protects_a_key_starting_with_a_dash() {
        let argv = Tmux::return_key_argv("-x");
        assert_eq!(argv[4], "-x");
        assert_eq!(argv[3], "--");
        assert_eq!(argv[1], "-T");
        assert_eq!(escape_return_key("-x"), "-x");
    }

    /// Session-name validation: project slugs always pass, tmux separators
    /// and wildcards never do. This validates the NAME only - `=name:` and
    /// `%N` targets are built by the callers, never passed here.
    #[test]
    fn checked_session_name_refuses_separators_and_controls() {
        assert_eq!(Tmux::checked_session_name("mx-w"), Ok(()));
        assert_eq!(Tmux::checked_session_name("worker-1"), Ok(()));
        assert!(Tmux::checked_session_name("mx-w:0").is_err(), ":");
        assert!(Tmux::checked_session_name("mx.w").is_err(), ".");
        assert!(Tmux::checked_session_name("mx,w").is_err(), ",");
        assert!(Tmux::checked_session_name("mx%w").is_err(), "%");
        assert!(Tmux::checked_session_name("mx;w").is_err(), ";");
        assert!(Tmux::checked_session_name("mx\tw").is_err(), "control");
        assert!(Tmux::checked_session_name("").is_err(), "empty");
        for bad in ["mx w", "a:b", "%0"] {
            assert!(Tmux::checked_session_name(bad).is_err(), "{bad:?}");
        }
        assert!(crate::tmux::session::valid_session_name("w-1_x"));
    }

    /// TM-01 (BASE-02 probe): the orchestrator name is expanded into a
    /// `run-shell` `/bin/sh -c` string at press time, so `@mx_return` must
    /// hold the shell-quoted name. A safe name stays verbatim (the argv
    /// contract other tests pin), a payload becomes one literal word, and
    /// embedded single quotes are re-escaped the POSIX way.
    #[test]
    fn return_target_value_shell_quotes_the_orchestrator_name() {
        assert_eq!(Tmux::return_target_value("work"), "work");
        assert_eq!(Tmux::return_target_value(""), "");
        assert_eq!(
            Tmux::return_target_value("evil;touch pwned;#"),
            "'evil;touch pwned;#'".to_string()
        );
        assert_eq!(Tmux::return_target_value("my work"), "'my work'");
        assert_eq!(
            Tmux::return_target_value("it's;touch pwned;#"),
            "'it'\\''s;touch pwned;#'"
        );
        assert_eq!(Tmux::return_target_value(";"), "';'");
    }

    /// TM-03 (probed on tmux 3.8): only a word-final `;` is syntax - a bare
    /// `;` element, or a word ending in `;`, loses it to the separator -
    /// and `\;` at the end is stored as a literal `;`. Mid-word `;` is
    /// already literal data and must stay untouched. A trailing backslash
    /// stays exactly one backslash: tmux's argv unescaper flips only the
    /// final character before a word-final `;`, so the inserted `\` is
    /// consumed on every value and doubling would corrupt `a\;` into `a\\;`.
    #[test]
    fn trailing_semicolon_is_escaped_only_at_the_end_of_a_word() {
        assert_eq!(Tmux::escape_trailing_semicolon(";"), "\\;");
        assert_eq!(Tmux::escape_trailing_semicolon("x;"), "x\\;");
        assert_eq!(Tmux::escape_trailing_semicolon(";;"), ";\\;");
        assert_eq!(
            Tmux::escape_trailing_semicolon("  mx | return: ;"),
            "  mx | return: \\;"
        );
        assert_eq!(Tmux::escape_trailing_semicolon("a;b"), "a;b");
        assert_eq!(Tmux::escape_trailing_semicolon("a; b"), "a; b");
        assert_eq!(Tmux::escape_trailing_semicolon("plain"), "plain");
        assert_eq!(Tmux::escape_trailing_semicolon(""), "");
        // `--task 'write \'`: the trailing backslash must not be doubled.
        // tmux unescapes `write \` + `;` round-trips and `write \` + `\;`
        // back to `write \` either way (probed on tmux 3.8).
        assert_eq!(Tmux::escape_trailing_semicolon("write \\"), "write \\");
        // `a\;` ends in the separator, so the `;` is escaped and the
        // pre-existing backslash rides along as data: `a\` + `\;`.
        assert_eq!(Tmux::escape_trailing_semicolon("a\\;"), "a\\\\;");
    }

    /// TM-03: the ordinary chained argv is unchanged - same commands, same
    /// bare `;` separators, same values.
    #[test]
    fn configure_session_argv_chains_the_ordinary_commands() {
        let argv = Tmux::configure_session_argv("mx-w", Some("hint"), Some(("O", "work")), true)
            .expect("mx-w is a valid session name");
        let expected: Vec<String> = [
            "set-option",
            "-t",
            "=mx-w:",
            "status-right",
            "hint",
            ";",
            "set-option",
            "-t",
            "=mx-w:",
            "@mx_return",
            "work",
            ";",
            "bind-key",
            "-T",
            "prefix",
            "--",
            "O",
            "run-shell",
            "tmux switch-client -t =#{@mx_return}",
            ";",
            "set-option",
            "-w",
            "-t",
            "=mx-w:",
            "extended-keys",
            "on",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(argv, expected);
        assert!(Tmux::configure_session_argv("mx-w", None, None, false)
            .expect("mx-w is a valid session name")
            .is_empty());
    }

    /// TM-03: a literal `;` in every slot is data, never a separator. The
    /// hint and the key reach tmux as `\;`, the orchestrator target as the
    /// shell-quoted `';'`, and the only bare `;` elements left are the two
    /// separators between the three commands.
    #[test]
    fn configure_session_argv_treats_a_literal_semicolon_as_data() {
        let argv = Tmux::configure_session_argv("mx-w", Some(";"), Some((";", ";")), false)
            .expect("mx-w is a valid session name");
        let expected: Vec<String> = [
            "set-option",
            "-t",
            "=mx-w:",
            "status-right",
            "\\;",
            ";",
            "set-option",
            "-t",
            "=mx-w:",
            "@mx_return",
            "';'",
            ";",
            "bind-key",
            "-T",
            "prefix",
            "--",
            "\\;",
            "run-shell",
            "tmux switch-client -t =#{@mx_return}",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(argv, expected);
        assert_eq!(argv.iter().filter(|arg| *arg == ";").count(), 2);
    }

    /// TM-03: an orchestrator named exactly `;` reaches the hint builder as
    /// the tail of the displayed text (`... returns to ;`); the trailing
    /// escape keeps that final `;` as data instead of truncating the hint
    /// at the parser separator.
    #[test]
    fn configure_session_argv_keeps_a_final_semicolon_in_the_hint() {
        let argv = Tmux::configure_session_argv(
            "mx-w",
            Some("  mx | prefix O returns to ;"),
            Some(("O", ";")),
            false,
        )
        .expect("mx-w is a valid session name");
        assert!(
            argv.iter()
                .any(|arg| arg == "  mx | prefix O returns to \\;"),
            "{argv:?}"
        );
        assert!(
            argv.iter().any(|arg| arg == "';'"),
            "orchestrator `;` must stay shell-quoted data: {argv:?}"
        );
    }

    /// The single target rule: `session_target`/`pane_target` validate the
    /// name before building `=name` / `=name:`, and every probe and pane
    /// address goes through them. A name carrying a tmux separator or a
    /// space used to be pasted into `=name` by `session_state`/`session_live`
    /// by hand, so a record edited to `mx-a:0` probed window `0` of `a`
    /// instead of being refused. No tmux runs here: validation happens
    /// before any call.
    #[test]
    fn exact_match_targets_refuse_an_unusable_session_name() {
        let tmux = Tmux::new("mx-test");
        for bad in ["mx w", "a:b", "%"] {
            for built in [Tmux::session_target(bad), Tmux::pane_target(bad)] {
                let err = built.expect_err("an unusable name must be refused");
                assert!(
                    err.contains("invalid tmux session name"),
                    "{bad:?} produced an unexpected message: {err}"
                );
                assert!(err.contains(bad), "the message must name {bad:?}: {err}");
            }
            let err = tmux
                .session_state(bad)
                .expect_err("session_state must refuse the name, not probe tmux");
            assert!(err.contains("invalid tmux session name"), "{bad:?}: {err}");
            assert!(
                !tmux.session_live(bad),
                "{bad:?} must not read as a live session"
            );
            assert!(
                Tmux::configure_session_argv(bad, Some("hint"), Some(("O", "w")), true).is_err(),
                "{bad:?} must not reach a -t argument"
            );
        }
        // A valid project slug still yields exactly the two forms, byte for
        // byte - the argv the fake tmux logs.
        assert_eq!(Tmux::session_target("mx-lead").as_deref(), Ok("=mx-lead"));
        assert_eq!(Tmux::pane_target("mx-lead").as_deref(), Ok("=mx-lead:"));
    }

    /// TM-03: `has-session` classification distinguishes a dead server
    /// (transport failure - the fake tmux's `MX_FAKE_TMUX_FAIL` answer,
    /// "error connecting to server") from a genuinely absent session
    /// ("can't find session", no server at all after a reboot).
    #[test]
    fn session_probe_distinguishes_a_dead_server_from_an_absent_session() {
        assert_eq!(Tmux::classify_session_probe(true, ""), Ok(true));
        assert_eq!(
            Tmux::classify_session_probe(false, "can't find session: mx-x"),
            Ok(false)
        );
        assert_eq!(
            Tmux::classify_session_probe(false, "no server running on /tmp/tmux-1000/mx"),
            Ok(false)
        );
        assert_eq!(
            Tmux::classify_session_probe(
                false,
                "error connecting to /tmp/tmux-1000/mx (No such file or directory)"
            ),
            Ok(false)
        );
        let err = Tmux::classify_session_probe(false, "error connecting to server")
            .expect_err("a wedged server must not read as absent");
        assert_eq!(err, "error connecting to server");
    }

    /// A whole-server listing treats "connection refused" the same way
    /// `session_absent_text` does: the server is not answering, so nothing
    /// exists to list.
    #[test]
    fn server_absent_text_reads_connection_refused_as_absent() {
        assert!(Tmux::server_absent_text("connection refused"));
        assert!(Tmux::server_absent_text(
            "no server running on /tmp/tmux-1000/mx"
        ));
        assert!(!Tmux::server_absent_text("error connecting to server"));
    }

    /// TM-03: `list-panes` liveness classification makes the same
    /// distinction - a transport failure is an error, never a dead pane.
    #[test]
    fn live_probe_distinguishes_a_dead_server_from_a_dead_pane() {
        assert_eq!(Tmux::classify_live_probe(true, "0\n", ""), Ok(true));
        assert_eq!(Tmux::classify_live_probe(true, "1\n1\n", ""), Ok(false));
        // A success with no answer at all is an unknown state, not a verdict.
        assert!(Tmux::classify_live_probe(true, "", "").is_err());
        assert!(Tmux::classify_live_probe(true, "\n", "").is_err());
        assert_eq!(
            Tmux::classify_live_probe(false, "", "can't find session: mx-x"),
            Ok(false)
        );
        assert_eq!(
            Tmux::classify_live_probe(
                false,
                "",
                "error connecting to /tmp/tmux-1000/mx (No such file or directory)"
            ),
            Ok(false)
        );
        let err = Tmux::classify_live_probe(false, "", "error connecting to server")
            .expect_err("a wedged server must not read as a dead pane");
        assert_eq!(err, "error connecting to server");
    }
}
