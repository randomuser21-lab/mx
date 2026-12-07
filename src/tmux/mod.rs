use std::env;
use std::process::{Command as Process, Output, Stdio};

mod capture;
mod run;
mod send;
mod session;

pub(crate) use crate::backend::PaneInfo;

/// The tmux implementation of [`crate::backend::Backend`].
#[derive(Debug)]
pub(crate) struct Tmux {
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

impl Tmux {
    pub(crate) fn new(socket: &str) -> Self {
        Tmux {
            socket: socket.trim().to_string(),
            version: std::sync::OnceLock::new(),
        }
    }

    /// The server a worker record refers to. An empty socket is the
    /// pre-migration shared server, not the project's current server.
    pub(crate) fn for_record(socket: &str) -> Self {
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

    pub(crate) fn run<I, S>(&self, args: I) -> Result<Output, String>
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
        run::drive(child)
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
        Tmux::enable_extended_keys(self, session);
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
        Tmux::set_status_hint(self, session, text);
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
pub(crate) fn escape_status_text(text: &str) -> String {
    crate::util::display_safe(text, false).replace('#', "##")
}

pub(crate) fn inside_tmux() -> bool {
    env::var_os("TMUX").is_some_and(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::escape_status_text;

    #[test]
    fn status_text_cannot_expand_tmux_format() {
        let out = escape_status_text("mx | returns to x#(touch /tmp/pwned) #[fg=red]\x1b[2J");
        assert!(out.contains("##("), "{out}");
        assert!(!out.contains("x#("), "unescaped #( survived: {out}");
        assert!(out.contains("##[fg=red]"), "{out}");
        assert!(!out.contains('\x1b'), "control character survived: {out:?}");
    }
}
