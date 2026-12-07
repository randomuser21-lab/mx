//! The session backend contract.
//!
//! mx talks to tmux through exactly one seam: every call goes through
//! [`Backend`], and `worker.rs` — the lifecycle hub — only ever sees
//! `&dyn Backend`. The concrete `tmux::Tmux` is chosen at the edge (the CLI,
//! the MCP server, the dashboard) and handed down.
//!
//! The point is not to replace tmux today: it is to make the cost of a
//! different supervisor one implementation plus one constructor, instead of a
//! rewrite of 58 call sites. A future in-process daemon (pty + ring buffer,
//! one socket per worker) would implement this trait and nothing else.
//!
//! The trait is object-safe on purpose: no generics, no associated types, and
//! `Send + Sync` so a handle can be shared with the refresh thread.

use crate::term::Key;

/// One pane as a backend last saw it.
#[derive(Clone, Debug, Default)]
pub(crate) struct PaneInfo {
    pub dead: bool,
    /// The program the pane is running, as `#{pane_current_command}` reports
    /// it. Empty when the backend did not answer that column.
    pub command: String,
    /// Unix seconds of the window's last activity, `0` when the backend did
    /// not report one. A wedged harness stops bumping this while its pane
    /// stays alive, which is the only liveness signal mx has after a spawn.
    pub activity: u64,
}

/// Everything mx needs from a session supervisor.
///
/// Implementations must keep two invariants the rest of mx relies on:
///
/// - **Exact targets.** A name is matched exactly (`=name`), never by prefix,
///   so a worker cannot address a sibling whose name shares its stem.
/// - **A dead pane is not a dead session.** `has_session` stays true after the
///   harness exits; [`Backend::session_live`] is what callers gate a send on.
///
/// The contract is deliberately wider than what the single implementation
/// exercises through `dyn` today: some methods are still reached on the
/// concrete `tmux::Tmux` at the edges (the CLI, the MCP server, the
/// dashboard). They are part of the seam, not dead weight — a second backend
/// has to answer all of them — so the few unused ones carry a per-method
/// `#[allow(dead_code)]` rather than silencing the whole trait.
pub(crate) trait Backend: Send + Sync {
    /// The server this handle talks to. Empty means the legacy shared server.
    fn socket(&self) -> &str;

    /// True when the backend binary or socket can be reached at all.
    #[allow(dead_code)]
    fn available(&self) -> bool;

    // --- sessions

    #[allow(dead_code)]
    fn has_session(&self, name: &str) -> bool;

    /// Like [`Backend::has_session`], but reports transport failures instead
    /// of hiding them as "absent". A dead socket must not make mx mark a live
    /// worker as killed.
    fn session_state(&self, name: &str) -> Result<bool, String>;

    /// True while the session exists and at least one pane is alive.
    #[allow(dead_code)]
    fn session_live(&self, name: &str) -> bool;

    fn new_session(
        &self,
        name: &str,
        dir: &str,
        command: &str,
        envs: &[(String, String)],
    ) -> Result<(), String>;

    fn kill_session(&self, session: &str) -> Result<(), String>;

    fn sessions(&self) -> Vec<String>;

    /// Every pane on the server as `(session, pane)`, with the liveness
    /// columns the status pass needs. One call for the whole server.
    #[allow(dead_code)]
    fn panes_state(&self) -> Result<Vec<(String, PaneInfo)>, String>;

    /// Every pane as `(tty, session)`, for caller identity.
    #[allow(dead_code)]
    fn pane_ttys(&self) -> Option<Vec<(String, String)>>;

    // --- the pane

    fn capture(&self, session: &str, lines: usize) -> Result<String, String>;

    #[allow(dead_code)]
    fn send_text(&self, session: &str, text: &str) -> Result<(), String>;

    /// Type without submitting. A newline is pasted as one bracketed block.
    #[allow(dead_code)]
    fn type_text(&self, session: &str, text: &str) -> Result<(), String>;

    fn press_enter(&self, session: &str) -> Result<(), String>;

    #[allow(dead_code)]
    fn send_key(&self, session: &str, key: Key) -> Result<(), String>;

    /// Best-effort: some harnesses warn that modified Enter is lost without
    /// it, and older servers reject the option.
    #[allow(dead_code)]
    fn enable_extended_keys(&self, session: &str);

    // --- attaching

    #[allow(dead_code)]
    fn attach(&self, session: &str) -> Result<(), String>;

    #[allow(dead_code)]
    fn switch_client(&self, session: &str) -> Result<(), String>;

    fn current_session(&self) -> Option<String>;

    #[allow(dead_code)]
    fn current_client_tty(&self) -> Option<String>;

    // --- presentation and identity

    /// Set the session's status line fragment. Assigns, never appends.
    #[allow(dead_code)]
    fn set_status_hint(&self, session: &str, text: &str);

    #[allow(dead_code)]
    fn bind_return_key(&self, key: &str, orchestrator: &str) -> Result<(), String>;

    /// Expand one format string for a pane, e.g. `#{session_name}`.
    #[allow(dead_code)]
    fn display_message(&self, pane: &str, format: &str) -> Option<String>;
}
