use super::PaneInfo;
use super::Tmux;
use super::run::stderr_of;

impl Tmux {
    pub(crate) fn capture(&self, session: &str, lines: usize) -> Result<String, String> {
        // capture-pane addresses a pane, so target the session's active pane.
        let target = format!("={session}:");
        let start = format!("-{}", lines.max(1));
        // The primary screen and the alternate screen each hold content the
        // other may lack: a full-screen harness paints the alternate while the
        // primary is blank, and tmux 3.8 returns an empty grid for `-a` on some
        // harnesses while the primary still has the visible text. Probe both
        // regardless of version (the old code only skipped `-a` on exactly
        // 3.8), then let `choose_capture` decide: non-empty plain content
        // wins, the alternate is only the fallback for a blank primary, and
        // an error surfaces only when both probes fail.
        let plain =
            self.capture_probe(vec!["capture-pane", "-p", "-J", "-t", &target, "-S", &start]);
        let alternate = self.capture_probe(vec!["capture-pane", "-p", "-J", "-t", &target, "-a"]);
        Self::choose_capture(plain, alternate)
    }

    /// One `capture-pane` probe as text-or-error: a spawn failure and a
    /// non-zero exit (no such session, no alternate screen) are both errors
    /// for this probe, so the caller can fall back to the other screen
    /// instead of mistaking a failed capture for an empty pane.
    fn capture_probe(&self, args: Vec<&str>) -> Result<String, String> {
        let out = self.run(args)?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).to_string())
        } else {
            let err = stderr_of(&out);
            Err(if err.is_empty() {
                "capture-pane failed".to_string()
            } else {
                err
            })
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

    pub(crate) fn sessions(&self) -> Vec<String> {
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
    pub(crate) fn panes_state(&self) -> Result<Vec<(String, PaneInfo)>, String> {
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
                || Self::socket_is_gone(&out)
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

    pub(crate) fn current_session(&self) -> Option<String> {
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

    pub(crate) fn current_client_tty(&self) -> Option<String> {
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

    /// Every pane of every session on this server as `(tty, session name)`.
    ///
    /// Identity resolution needs the pane's controlling terminal: a worker can
    /// unset `TMUX_PANE` and `MX_AGENT`, but `/proc/self/stat` still names the
    /// tty its harness was started on, and this query maps that tty back to
    /// the session (and so to the worker record).
    pub(crate) fn pane_ttys(&self) -> Option<Vec<(String, String)>> {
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
            Tmux::choose_capture(Err("plain boom".to_string()), Err("alternate boom".to_string())),
            Err("plain boom".to_string())
        );
        assert_eq!(
            Tmux::choose_capture(Err("plain boom".to_string()), Ok(String::new())),
            Ok(String::new())
        );
    }
}
