use super::run::{stderr_of, tmux_error};
use super::PaneInfo;
use super::Tmux;

impl Tmux {
    pub(crate) fn capture(&self, session: &str, lines: usize) -> Result<String, String> {
        // capture-pane addresses a pane, so target the session's active pane;
        // `pane_target` is the shared checked builder (`=name:`).
        let target = Tmux::pane_target(session)?;
        self.capture_target(&target, lines, false)
    }

    /// `capture` addressed to one pane by its immutable `pane_id`
    /// (`%N`) instead of a session's active pane, so a composer check
    /// reads the incarnation the caller located, not a successor. The
    /// parked-task recovery probes both screens on purpose (the composer can
    /// paint the alternate while the primary is non-empty), so this path keeps
    /// the unconditional alternate probe.
    pub(crate) fn capture_pane(&self, pane_id: &str, lines: usize) -> Result<String, String> {
        self.capture_target(pane_id, lines, true)
    }

    fn capture_target(
        &self,
        target: &str,
        lines: usize,
        always_probe_alternate: bool,
    ) -> Result<String, String> {
        let start = format!("-{}", lines.max(1));
        // The primary screen and the alternate screen each hold content the
        // other may lack: a full-screen harness paints the alternate while the
        // primary is blank, and tmux 3.8 returns an empty grid for `-a` on some
        // harnesses while the primary still has the visible text. Probe both
        // regardless of version (the old code only skipped `-a` on exactly
        // 3.8), then let `choose_capture` decide: non-empty plain content
        // wins, the alternate is only the fallback for a blank primary, and
        // an error surfaces only when both probes fail.
        let plain = self.capture_probe(vec![
            "capture-pane",
            "-p",
            "-J",
            "-t",
            &target,
            "-S",
            &start,
        ]);
        // Only pay for the alternate-screen probe when the primary is blank
        // or failed: a non-empty primary always wins in `choose_capture`, so
        // probing `-a` unconditionally doubled every capture on the hot path.
        let needs_alternate =
            always_probe_alternate || !matches!(&plain, Ok(text) if !text.trim().is_empty());
        let alternate = if needs_alternate {
            self.capture_probe(vec!["capture-pane", "-p", "-J", "-t", &target, "-a"])
        } else {
            Err(String::new())
        };
        let text = Self::choose_capture(plain, alternate)?;
        // `-S -N` is a scrollback *offset*: tmux returns N lines of history
        // plus the whole visible screen, so `--lines 3` printed six and
        // `--lines 0` printed the viewport. Every caller passes this number to
        // mean "the last N lines", so the cap belongs here.
        Ok(Self::tail_lines(&text, lines))
    }

    /// The last `lines` lines of a capture, newline-terminated like the raw
    /// `capture-pane` output. `lines` is at least 1 (`--lines 0` is not a
    /// request for nothing; it is the viewport-sized default every caller
    /// already relies on).
    fn tail_lines(text: &str, lines: usize) -> String {
        let keep = lines.max(1);
        // Walk backwards only far enough for the kept tail instead of
        // collecting every line of a large capture into a Vec.
        let mut start = text.len();
        let mut seen = 0usize;
        for (idx, _) in text.char_indices().rev() {
            if text.as_bytes()[idx] == b'\n' && idx + 1 < text.len() {
                seen += 1;
                if seen == keep {
                    start = idx + 1;
                    break;
                }
            }
        }
        if seen < keep {
            start = 0;
        }
        let mut out = text[start..].to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out
    }

    /// One `capture-pane` probe as text-or-error: a spawn failure and a
    /// non-zero exit (no such session, no alternate screen) are both errors
    /// for this probe, so the caller can fall back to the other screen
    /// instead of mistaking a failed capture for an empty pane. The stdout
    /// is the pane's raw screen: the caller renders it or matches text
    /// against it, so it is sanitized here at the source (`*_raw` would be
    /// the alternative contract; this keeps every caller safe by default).
    fn capture_probe(&self, args: Vec<&str>) -> Result<String, String> {
        let out = self.run(args)?;
        if out.status.success() {
            Ok(crate::util::sanitize_terminal_text(
                &String::from_utf8_lossy(&out.stdout),
            ))
        } else {
            Err(tmux_error("capture-pane", &out))
        }
    }

    /// TM-02: pick between the two probes. Non-empty plain content always
    /// wins, even when the alternate probe failed. A blank (but successful)
    /// plain capture falls back to the alternate, and its error only
    /// surfaces when the plain probe failed too, in which case the first
    /// (plain) error is propagated.
    fn choose_capture(
        plain: Result<String, String>,
        alternate: Result<String, String>,
    ) -> Result<String, String> {
        match plain {
            Ok(text) if !text.trim().is_empty() => Ok(text),
            Ok(text) => match alternate {
                Ok(alternate_text) => Ok(alternate_text),
                Err(_) => Ok(text),
            },
            Err(first) => match alternate {
                Ok(alternate_text) => Ok(alternate_text),
                Err(_) => Err(first),
            },
        }
    }

    /// Every session name on this server, with transport failures reported
    /// (TM-03). A server that is not running - or whose socket file a reboot
    /// removed - is a real empty listing, exactly as `panes_state` treats
    /// it; any other failure is an `Err`, never an empty list a caller can
    /// mistake for "no sessions exist".
    pub(crate) fn sessions_state(&self) -> Result<Vec<String>, String> {
        let out = self.run(["list-sessions", "-F", "#{session_name}"])?;
        Self::classify_sessions_probe(
            out.status.success(),
            &String::from_utf8_lossy(&out.stdout),
            &stderr_of(&out),
        )
    }

    /// Classify one `list-sessions` result: success lists the names, a
    /// recognized absent server is an empty listing, anything else is an
    /// `Err` carrying the sanitized stderr.
    fn classify_sessions_probe(
        success: bool,
        stdout: &str,
        err: &str,
    ) -> Result<Vec<String>, String> {
        if success {
            return Ok(stdout
                .lines()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(ToString::to_string)
                .collect());
        }
        if Self::server_absent_text(&err.to_lowercase()) {
            Ok(Vec::new())
        } else {
            Err(err.to_string())
        }
    }

    /// Best-effort session listing for callers whose semantics are "error =
    /// no sessions": a transport failure reads as an empty list on purpose.
    /// `doctor`'s live-worker count is a diagnostic listing (its owner can
    /// switch it to `sessions_state` and warn, not yet migrated) and
    /// identity's unmanaged-session heuristic must fall through to "unknown
    /// orchestrator", never guess. Listing decisions that change outcomes
    /// use `sessions_state`.
    pub(crate) fn sessions(&self) -> Vec<String> {
        self.sessions_state().unwrap_or_else(|e| {
            crate::log::warning("tmux", &format!("listing sessions failed: {e}"));
            Vec::new()
        })
    }

    /// Pane snapshot with transport failures preserved. Collapsing a missing
    /// tmux binary or a broken socket into "no sessions" made callers mark
    /// live workers as exited.
    ///
    /// The liveness columns ride along in the same format string rather than
    /// costing a second `list-panes` per refresh. Columns, tab-separated, in
    /// order: `#{session_name}`, `#{pane_dead}`, `#{pane_current_command}`,
    /// `#{window_activity}`, `#{pane_id}` (the pane's stable `%N`, empty
    /// when a tmux does not answer it). Parsing is positional and defensive:
    /// a missing trailing column degrades to its default, and the pane id
    /// keys the caller's per-incarnation bookkeeping. Names and commands
    /// come from tmux and can carry anything, so the `pane_id` and the
    /// command are sanitized here, at the source.
    pub(crate) fn panes_state(&self) -> Result<Vec<(String, PaneInfo)>, String> {
        let format = "#{session_name}\t#{pane_dead}\t#{pane_current_command}\t#{window_activity}\t#{pane_id}";
        let out = self.run(["list-panes", "-a", "-F", format])?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let lower = err.to_lowercase();
            // A server that is not running has no sessions; that is a real
            // empty snapshot. A socket file a reboot removed is the same
            // thing. Any other failure is an unknown state.
            if Self::server_absent_text(&lower) {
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
            let dead = columns.next().is_some_and(|s| s.trim() == "1");
            let command = columns.next().unwrap_or("");
            let activity = columns
                .next()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            let pane_id = columns.next().unwrap_or("").trim();
            panes.push((
                session.to_string(),
                PaneInfo {
                    pane_id: crate::util::display_safe(pane_id, false),
                    dead,
                    command: crate::util::display_safe(command, false),
                    activity,
                },
            ));
        }
        Ok(panes)
    }

    /// Locate the live pane of `session` by its immutable tmux
    /// `pane_id` (`%N`): one targeted `list-panes` asking for
    /// `#{pane_id}` and `#{pane_dead}`.
    ///
    /// Session names are deterministic and survive a restart, so
    /// addressing `=session:` (the session's active pane, whoever owns
    /// it now) cannot tell the incarnation the caller located from
    /// its successor. The `pane_id` can: a respawn/recreation gets a
    /// new id, and `-t %N` stops resolving once a pane is gone.
    ///
    /// A worker session holds one pane, so the first parseable line
    /// is the pane. Anything else is an `Err` naming the session: a
    /// transport failure, an unparseable listing, or a pane reported
    /// dead (the fake's absent sentinel is `%0` with `dead=1`; a real
    /// `%0` with `dead=0` is a live first pane and is accepted).
    pub(crate) fn locate_pane(&self, session: &str) -> Result<PaneInfo, String> {
        let target = Tmux::pane_target(session)?;
        let out = self.run([
            "list-panes",
            "-t",
            &target,
            "-F",
            "#{pane_id}\t#{pane_dead}",
        ])?;
        if !out.status.success() {
            return Err(tmux_error("list-panes", &out));
        }
        // Split on the raw tabs first: sanitize_terminal_text would turn them
        // into spaces and hide the columns. Each field is sanitized in the
        // parser instead.
        let stdout = String::from_utf8_lossy(&out.stdout);
        match Self::parse_pane_locator(&stdout) {
            Some(pane) if !pane.dead => Ok(pane),
            _ => Err(format!(
                "worker session `{}` has no live pane",
                crate::util::display_safe(session, false)
            )),
        }
    }

    /// Re-locate `session`'s pane and require the incarnation the
    /// caller already located: same `pane_id`, still alive. A changed
    /// id means a restart/respawn landed between the caller's locate
    /// and this check, so whatever was aimed at the old incarnation
    /// must not be reported as delivered to the new one.
    pub(crate) fn verify_pane_incarnation(
        &self,
        session: &str,
        pane_id: &str,
    ) -> Result<(), String> {
        let current = self.locate_pane(session)?;
        if current.pane_id != pane_id {
            return Err(format!(
                "pane incarnation changed for session `{}` (was {}, now {}); message not sent to the new pane",
                crate::util::display_safe(session, false),
                crate::util::display_safe(pane_id, false),
                crate::util::display_safe(&current.pane_id, false)
            ));
        }
        Ok(())
    }

    /// Parse one targeted `#{pane_id}\t#{pane_dead}` listing: the
    /// first line whose first column is a `%N` pane id. `dead` rides
    /// along so the caller can refuse a dead pane instead of typing
    /// into a corpse. `None` when no line parses - including the empty
    /// answer, which the caller reports as an unknown state rather than
    /// "no live pane" evidence.
    fn parse_pane_locator(stdout: &str) -> Option<PaneInfo> {
        stdout.lines().find_map(|line| {
            let mut columns = line.split('\t');
            let pane_id = columns.next()?.trim();
            let digits = pane_id.strip_prefix('%')?;
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(PaneInfo {
                pane_id: crate::util::display_safe(pane_id, false),
                dead: columns.next().is_some_and(|s| s.trim() == "1"),
                command: String::new(),
                activity: 0,
            })
        })
    }

    /// Best-effort `display-message -p FORMAT` probe: a transport failure or
    /// an empty answer reads as "absent" on purpose. Its callers only record
    /// a return target on the pressing session (`bind_return_key`), feed the
    /// orchestrator-name heuristic (`identity.rs`, `#S`) or pick the
    /// client `switch_client` moves (`#{client_tty}`); all degrade safely to
    /// no recording / the next fallback when tmux cannot answer, so no
    /// `Result` variant here.
    fn display_message(&self, format: &str) -> Option<String> {
        let out = self.run(["display-message", "-p", format]).ok()?;
        if !out.status.success() {
            return None;
        }
        let value = crate::util::display_safe(String::from_utf8_lossy(&out.stdout).trim(), false);
        if value.is_empty() {
            None
        } else {
            Some(value)
        }
    }

    /// The session `display-message -p '#S'` names: the attached client's
    /// session, or the server's most recent one without a client (that
    /// best-effort shape is the identity heuristic's contract).
    pub(crate) fn current_session(&self) -> Option<String> {
        self.display_message("#S")
    }

    /// The tty of the current client, `#{client_tty}`: `switch_client`
    /// retargets that client instead of guessing.
    pub(crate) fn current_client_tty(&self) -> Option<String> {
        self.display_message("#{client_tty}")
    }

    /// Every pane of every session on this server as `(tty, session name)`,
    /// with transport failures reported (TM-03).
    ///
    /// Identity resolution needs the pane's controlling terminal: a worker can
    /// unset `TMUX_PANE` and `MX_AGENT`, but `/proc/self/stat` still names the
    /// tty its harness was started on, and this query maps that tty back to
    /// the session (and so to the worker record). Identity maps a controlling
    /// tty to a session through this listing, and a dead server must not be
    /// indistinguishable from "no pane owns that tty" for a caller that
    /// decides on the difference (T1): identity uses this `Result` form
    /// directly and fails closed on `Err`. A recognized absent server is a
    /// real empty listing, as in `panes_state`.
    ///
    /// A dead pane kept by `remain-on-exit` still reports the tty it had, and
    /// the kernel has given that number to the next terminal by then: it is
    /// listed as `-`, which no caller's tty can match.
    pub(crate) fn pane_ttys_state(&self) -> Result<Vec<(String, String)>, String> {
        let format = "#{?pane_dead,-,#{pane_tty}} #{session_name}";
        let out = self.run(["list-panes", "-a", "-F", format])?;
        Self::classify_pane_ttys_probe(
            out.status.success(),
            &String::from_utf8_lossy(&out.stdout),
            &stderr_of(&out),
        )
    }

    /// Whether a session's own environment holds `key`. Any failure reads as
    /// "no": the one caller asks for positive evidence.
    pub(crate) fn session_env_has(&self, session: &str, key: &str) -> bool {
        Self::session_target(session)
            .and_then(|target| self.run(["show-environment", "-t", &target, key]))
            .is_ok_and(|out| {
                out.status.success()
                    && String::from_utf8_lossy(&out.stdout).starts_with(&format!("{key}="))
            })
    }

    /// Classify one `list-panes -a` tty listing: success parses the
    /// `(tty, session)` pairs, a recognized absent server is an empty
    /// listing, anything else is an `Err`.
    fn classify_pane_ttys_probe(
        success: bool,
        stdout: &str,
        err: &str,
    ) -> Result<Vec<(String, String)>, String> {
        if success {
            return Ok(stdout
                .lines()
                .filter_map(|line| {
                    let (tty, session) = line.split_once(' ')?;
                    Some((tty.trim().to_string(), session.trim().to_string()))
                })
                .collect());
        }
        if Self::server_absent_text(&err.to_lowercase()) {
            Ok(Vec::new())
        } else {
            Err(err.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Tmux;

    /// TM-02: plain content wins over a different alternate, and a failed
    /// alternate probe must not discard a good plain capture.
    #[test]
    fn capture_choice_prefers_non_empty_plain() {
        assert_eq!(
            Tmux::choose_capture(Ok("plain".to_string()), Ok("alternate".to_string())),
            Ok("plain".to_string())
        );
        assert_eq!(
            Tmux::choose_capture(Ok("plain".to_string()), Err("no alternate".to_string())),
            Ok("plain".to_string())
        );
    }

    /// TM-02: a blank plain capture falls back to the alternate, and a
    /// failed plain probe is rescued by a good alternate.
    #[test]
    fn capture_choice_falls_back_to_the_alternate_screen() {
        assert_eq!(
            Tmux::choose_capture(Ok("  \n".to_string()), Ok("alternate".to_string())),
            Ok("alternate".to_string())
        );
        assert_eq!(
            Tmux::choose_capture(Err("plain boom".to_string()), Ok("alternate".to_string())),
            Ok("alternate".to_string())
        );
        // A successful blank plain capture stays a successful empty
        // capture even when `-a` is unsupported on this pane.
        assert_eq!(
            Tmux::choose_capture(Ok(String::new()), Err("no alternate screen".to_string())),
            Ok(String::new())
        );
    }

    /// TM-02: only when both probes fail is there an error, and it is the
    /// first (plain) one.
    #[test]
    fn capture_choice_errors_only_when_both_probes_fail() {
        assert_eq!(
            Tmux::choose_capture(
                Err("plain boom".to_string()),
                Err("alternate boom".to_string())
            ),
            Err("plain boom".to_string())
        );
        assert_eq!(
            Tmux::choose_capture(Err("plain boom".to_string()), Ok(String::new())),
            Ok(String::new())
        );
    }

    /// T5: the pane locator parses the targeted `pane_id`/`pane_dead`
    /// listing the send path verifies against. `%0` with `dead=0` is a
    /// live first pane on a real server; only the dead flag (the fake's
    /// `%0`/`1` absent sentinel) refuses it.
    #[test]
    fn pane_locator_parses_pane_id_and_dead_flag() {
        let live = Tmux::parse_pane_locator("%3\t0\n").unwrap();
        assert_eq!(live.pane_id, "%3");
        assert!(!live.dead);
        let first = Tmux::parse_pane_locator("%0\t0\n").unwrap();
        assert_eq!(first.pane_id, "%0");
        assert!(!first.dead);
        let absent = Tmux::parse_pane_locator("%0\t1\n").unwrap();
        assert_eq!(absent.pane_id, "%0");
        assert!(absent.dead);
        // A later parseable line still counts when the first is junk.
        let second = Tmux::parse_pane_locator("noise\n%7\t0\n").unwrap();
        assert_eq!(second.pane_id, "%7");
        assert!(Tmux::parse_pane_locator("").is_none());
        assert!(Tmux::parse_pane_locator("%x\t0\n").is_none());
        assert!(Tmux::parse_pane_locator("%\t0\n").is_none());
    }

    /// TM-03: `list-sessions` classification distinguishes a dead server
    /// (transport failure) from a server with no sessions (a real empty
    /// listing after a reboot removed the socket).
    #[test]
    fn sessions_probe_distinguishes_a_dead_server_from_no_sessions() {
        assert_eq!(
            Tmux::classify_sessions_probe(true, "mx-a\n\nmx-b\n", ""),
            Ok(vec!["mx-a".to_string(), "mx-b".to_string()])
        );
        assert_eq!(
            Tmux::classify_sessions_probe(false, "", "no server running on /tmp/tmux-1000/mx"),
            Ok(Vec::new())
        );
        assert_eq!(
            Tmux::classify_sessions_probe(
                false,
                "",
                "error connecting to /tmp/tmux-1000/mx (No such file or directory)"
            ),
            Ok(Vec::new())
        );
        let err = Tmux::classify_sessions_probe(false, "", "error connecting to server")
            .expect_err("a wedged server must not read as an empty listing");
        assert_eq!(err, "error connecting to server");
    }

    /// TM-03: the pane-tty listing makes the same distinction - a transport
    /// failure is an error, only a recognized absent server is empty.
    #[test]
    fn pane_ttys_probe_distinguishes_a_dead_server_from_no_panes() {
        assert_eq!(
            Tmux::classify_pane_ttys_probe(
                true,
                "/dev/pts/1 mx-a\nno-space-here\n/dev/pts/2 mx-b\n",
                ""
            ),
            Ok(vec![
                ("/dev/pts/1".to_string(), "mx-a".to_string()),
                ("/dev/pts/2".to_string(), "mx-b".to_string()),
            ])
        );
        assert_eq!(
            Tmux::classify_pane_ttys_probe(false, "", "no server running on /tmp/tmux-1000/mx"),
            Ok(Vec::new())
        );
        let err = Tmux::classify_pane_ttys_probe(false, "", "error connecting to server")
            .expect_err("a wedged server must not read as no panes");
        assert_eq!(err, "error connecting to server");
    }
}
