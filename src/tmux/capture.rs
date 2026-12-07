use super::PaneInfo;
use super::Tmux;

impl Tmux {
    pub(crate) fn capture(&self, session: &str, lines: usize) -> Result<String, String> {
        // capture-pane addresses a pane, so target the session's active pane.
        let target = format!("={session}:");
        let start = format!("-{}", lines.max(1));
        // The primary screen and the alternate screen each hold content the
        // other may lack: a full-screen harness paints the alternate while the
        // primary is blank, and tmux 3.8 returns an empty grid for `-a` on some
        // harnesses while the primary still has the visible text. Probe both and
        // keep the one with more content, so the choice no longer hinges on a
        // version guess (the old code only skipped `-a` on exactly 3.8).
        let plain = self.run(["capture-pane", "-p", "-J", "-t", &target, "-S", &start])?;
        let plain_text = String::from_utf8_lossy(&plain.stdout).to_string();
        let alternate = self.run(["capture-pane", "-p", "-J", "-t", &target, "-a"])?;
        let alternate_text = String::from_utf8_lossy(&alternate.stdout).to_string();
        // Prefer the primary visible screen (the final output read_worker/capture
        // exist to surface); only fall back to the alternate screen when the
        // primary is empty.
        if plain_text.trim().is_empty() {
            Ok(alternate_text)
        } else {
            Ok(plain_text)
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

    /// Expand one tmux format string for a pane, e.g. `#{session_name}`.
    ///
    /// Every tmux call goes through this module, so identity lookups that need
    /// a specific pane target this instead of spawning `tmux` by hand. Returns
    /// `None` on a transport error or an empty answer, which callers treat as
    /// "no answer" rather than a failure.
    pub(crate) fn display_message(&self, pane: &str, format: &str) -> Option<String> {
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
