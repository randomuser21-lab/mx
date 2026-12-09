use std::process::Output;

use super::escape_status_text;
use super::run::stderr_of;
use super::Tmux;

impl Tmux {
    pub(crate) fn has_session(&self, name: &str) -> bool {
        let target = format!("={name}");
        self.run(["has-session", "-t", &target])
            .is_ok_and(|o| o.status.success())
    }

    /// Like `has_session`, but reports transport failures instead of hiding
    /// them as "absent". A dead socket must not make mx mark a live worker as
    /// killed.
    pub(crate) fn session_state(&self, name: &str) -> Result<bool, String> {
        let target = format!("={name}");
        let out = self.run(["has-session", "-t", &target])?;
        if out.status.success() {
            return Ok(true);
        }
        let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if err.contains("can't find session")
            || err.contains("session not found")
            || err.contains("no server running")
            || err.contains("no sessions")
            || err.contains("connection refused")
            // A reboot clears /tmp, so the socket file is gone and tmux
            // answers `error connecting to <path> (No such file or
            // directory)`. Nothing is listening, so the session is absent and
            // a restart must be allowed to recreate the server.
            || Self::socket_is_gone(&out)
        {
            Ok(false)
        } else {
            Err(stderr_of(&out))
        }
    }

    /// True when tmux could not find its socket file at all, which is what a
    /// reboot leaves behind. Any other connect failure - a permission error, a
    /// wedged server - stays a real error.
    pub(super) fn socket_is_gone(out: &Output) -> bool {
        let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
        err.contains("error connecting to") && err.contains("no such file or directory")
    }

    /// True while the session exists and at least one pane is alive. With
    /// remain-on-exit, the session survives its harness; this is what callers
    /// need to decide whether to send or attach.
    pub(crate) fn session_live(&self, name: &str) -> bool {
        let target = format!("={name}:");
        self.run(["list-panes", "-t", &target, "-F", "#{pane_dead}"])
            .is_ok_and(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .any(|l| l.trim() == "0")
            })
    }

    pub(crate) fn new_session(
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
        let target = format!("={name}:");
        let session_target = format!("={name}");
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

    pub(crate) fn set_status_hint(&self, session: &str, text: &str) {
        // Session option, not a global one: `-g` would append the hint to the
        // server-wide status-right, leaking it into every session on the
        // server and growing without bound on each spawn.
        // tmux expands `#(...)` and `#[...]` in an option value, and the
        // orchestrator name comes from a config file or a record. Doubling
        // every `#` makes the hint literal text: without this, a name such as
        // `x#(sh -c ...)` runs a shell command on the next status redraw.
        let text = escape_status_text(text);
        let target = format!("={session}:");
        // Assign, never append: a restart re-sends the hint, and `-a` grew
        // status-right by one fragment per restart for the life of the
        // session.
        let _ = self.run(["set-option", "-t", &target, "status-right", &text]);
    }

    /// Cap the scrollback of new panes on this server.
    ///
    /// tmux defaults to 50000 lines per pane and a user `~/.tmux.conf` may
    /// raise it further: at 200x50 a full pane costs 15-68 MB of the server's
    /// resident set, 10-25x what mx can ever display. The dashboard previews
    /// at most `PREVIEW_CAPTURE_LINES` lines, so a far smaller history keeps
    /// everything mx shows. A tmux that rejects the option keeps its default;
    /// the failure is deliberately ignored.
    ///
    /// Both options are server-wide, so this runs on *every* spawn instead of
    /// once per socket. A per-socket "already set" flag outlives the server it
    /// describes: a server that dies (all workers killed) and respawns inside
    /// the same process would otherwise keep the 50000-line default. The cost
    /// is one extra `set-option -g` fork per spawn (~15 ms) on a path that is
    /// not hot; correctness across a respawn is worth it. The two `set-option
    /// -g` ride a single tmux invocation (commands separated by a bare `;`, the
    /// rule `new_session` already uses) instead of two forks.
    fn limit_scrollback(&self) {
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

    /// Escape a return key for tmux's command parser. A bare `;` in the
    /// `bind-key` argv is read as a command separator, not as the key: on
    /// tmux 3.8 `bind-key -T prefix ';' run-shell ...` fails with "too few
    /// arguments" and binds nothing, and even `C-;` is split into the
    /// unknown key `C-`. `\;` is the literal key in both shapes. Config
    /// loading refuses `;` outright; this keeps any other caller (the
    /// dashboard binds through the same helper) from ever handing tmux a
    /// separator as a key.
    fn escape_return_key(key: &str) -> String {
        key.replace(';', "\\;")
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
    fn return_key_argv(key: &str) -> Vec<String> {
        vec![
            "bind-key".to_string(),
            "-T".to_string(),
            "prefix".to_string(),
            Self::escape_return_key(key),
            "run-shell".to_string(),
            "tmux switch-client -t =#{@mx_return}".to_string(),
        ]
    }

    /// Record one session's return target (best effort).
    fn set_return_target(&self, session: &str, orchestrator: &str) {
        let target = format!("={session}:");
        let value = Self::return_target_value(orchestrator);
        let _ = self.run(["set-option", "-t", &target, "@mx_return", &value]);
    }

    pub(crate) fn bind_return_key(&self, key: &str, orchestrator: &str) -> Result<(), String> {
        if key.trim().is_empty() || orchestrator.trim().is_empty() {
            return Ok(());
        }
        // tmux key tables are server-global: a plain `bind-key ... switch-client
        // -t =ORCH` would be overwritten by the next spawn and retarget every
        // session on the server. The binding is therefore identical everywhere
        // and reads the pressing session's own `@mx_return` (see
        // `return_key_argv`); each session's target is set separately. The
        // dashboard runs inside the orchestrator session, so record it there.
        if let Some(current) = self.current_session() {
            self.set_return_target(&current, orchestrator);
        }
        let out = self.run(Self::return_key_argv(key))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(stderr_of(&out))
        }
    }

    pub(crate) fn switch_client(&self, session: &str) -> Result<(), String> {
        let target = format!("={session}");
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

    pub(crate) fn attach(&self, session: &str) -> Result<(), String> {
        let target = format!("={session}");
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
        Err(format!("tmux attach exited with {status}"))
    }

    pub(crate) fn kill_session(&self, session: &str) -> Result<(), String> {
        let target = format!("={session}");
        let out = self.run(["kill-session", "-t", &target])?;
        if out.status.success() || matches!(self.session_state(session), Ok(false)) {
            Ok(())
        } else {
            Err(stderr_of(&out))
        }
    }

    /// Best-effort: free-pi warns that modified Enter keys may not work while
    /// tmux has `extended-keys` off. Older tmux servers reject the option, so
    /// the result is deliberately ignored; the harness still gets plain Enter.
    pub(crate) fn enable_extended_keys(&self, session: &str) {
        let target = format!("={session}:");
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
    pub(crate) fn configure_session(
        &self,
        session: &str,
        status_hint: Option<&str>,
        return_key: Option<(&str, &str)>,
        extended_keys: bool,
    ) -> Result<(), String> {
        let target = format!("={session}:");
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
                Some((key, orchestrator)) => {
                    self.set_return_target(session, orchestrator);
                    self.bind_return_key(key, orchestrator)
                }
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
}

#[cfg(test)]
mod tests {
    use super::Tmux;

    #[test]
    fn return_key_argv_leaves_an_ordinary_key_untouched() {
        assert_eq!(
            Tmux::return_key_argv("O"),
            [
                "bind-key",
                "-T",
                "prefix",
                "O",
                "run-shell",
                "tmux switch-client -t =#{@mx_return}",
            ]
        );
        assert_eq!(Tmux::escape_return_key("C-o"), "C-o");
    }

    /// TM-01 (BASE-02 probe, tmux 3.8): a bare `;` key token is a tmux
    /// command separator, so it must reach `bind-key` escaped as `\;`
    /// (and as `C-\;` inside a modified key), never as a bare `;` element.
    #[test]
    fn return_key_argv_escapes_the_tmux_command_separator() {
        assert_eq!(Tmux::escape_return_key(";"), "\\;");
        assert_eq!(Tmux::escape_return_key("C-;"), "C-\\;");
        let argv = Tmux::return_key_argv(";");
        assert_eq!(argv[3], "\\;");
        assert!(
            !argv.iter().any(|arg| arg == ";"),
            "a bare separator survived: {argv:?}"
        );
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
}
