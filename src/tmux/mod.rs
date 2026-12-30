use std::env;
use std::path::PathBuf;
use std::process::{Command as Process, Output, Stdio};

mod capture;
mod launch;
mod run;
mod send;
mod session;

pub(crate) use launch::check_launch_size;

/// What a new session runs until the harness takes its pane over, a second at
/// most unless the launcher died.
pub(crate) const PLACEHOLDER: &str = "sleep";

/// One pane as the backend last saw it.
#[derive(Clone, Debug, Default)]
pub(crate) struct PaneInfo {
    /// The pane's stable tmux id (`%N`), empty when the query that
    /// filled this snapshot did not ask for it. A respawned/recreated
    /// pane gets a new id, so comparing ids distinguishes incarnations
    /// of one session where the session name alone cannot.
    pub(crate) pane_id: String,
    pub(crate) dead: bool,
    /// The program the pane is running, as `#{pane_current_command}` reports
    /// it. Empty when tmux did not answer that column.
    pub(crate) command: String,
    /// Unix seconds of the window's last activity, `0` when tmux did not
    /// report one. A wedged harness stops bumping this while its pane stays
    /// alive, which is the only liveness signal mx has after a spawn.
    pub(crate) activity: u64,
}

/// The tmux command runner: every tmux call in mx goes through this type.
#[derive(Debug)]
pub(crate) struct Tmux {
    pub socket: String,
    /// The server version, parsed from `-V`. `None` until a probe succeeds
    /// (a failed probe is not cached: the next call re-probes). A `OnceLock`
    /// rather than a cell is what keeps `Tmux` `Sync`, so one instance can be
    /// shared across threads.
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

    /// The server this process is a client of (`$TMUX`), addressed by path.
    pub(crate) fn of_client() -> Option<Self> {
        Some(Tmux::new(client_socket()?.to_str()?))
    }

    /// Whether `$TMUX` is this server. Only then can `switch-client` move the
    /// user's terminal; on any other server tmux has no client to move, or
    /// moves someone else's.
    pub(crate) fn holds_client(&self) -> bool {
        let Some(client) = client_socket() else {
            return false;
        };
        if self.socket.is_empty() {
            return true;
        }
        // An absolute `self.socket` replaces the directory in `join`.
        let own = crate::util::socket_dir().join(&self.socket);
        let canonical = |p: PathBuf| p.canonicalize().unwrap_or(p);
        canonical(own) == canonical(client)
    }

    fn base(&self) -> Process {
        let mut cmd = Process::new("tmux");
        if !self.socket.is_empty() {
            // `-L` takes a name, `-S` a path (see `of_client`).
            let flag = if self.socket.starts_with('/') {
                "-S"
            } else {
                "-L"
            };
            cmd.arg(flag).arg(&self.socket);
        }
        cmd
    }

    pub(super) fn run<I, S>(&self, args: I) -> Result<Output, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let child = self
            .base()
            // Without a UTF-8 locale (cron, a container, `LC_ALL=C`) tmux
            // prints every tab and non-ASCII byte of its answers as `_`: the
            // columns of a listing merged, and every worker read as exited.
            .arg("-u")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| spawn_error(&e))?;
        run::drive(child)
    }
}

/// One shared message for every tmux spawn failure (`mod.rs` and `send.rs`
/// used to format it twice, drifting). `send.rs` keeps a module-level twin
/// (its `load-buffer` child carries a piped stdin the shared `run` cannot
/// express); the message shape is pinned by both definitions.
fn spawn_error(e: &std::io::Error) -> String {
    format!(
        "cannot run tmux: {}",
        crate::util::display_safe(&e.to_string(), false)
    )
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

/// The socket path in `$TMUX` (`<path>,<server pid>,<session>`).
fn client_socket() -> Option<PathBuf> {
    let value = env::var("TMUX").ok()?;
    let path = value.rsplitn(3, ',').last()?;
    (!path.is_empty()).then(|| PathBuf::from(path))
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
