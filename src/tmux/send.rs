use std::process::Stdio;

use super::run::{drive, tmux_error};
use super::Tmux;

/// The one shared message for every tmux spawn failure (`mod.rs` and the
/// `load-buffer` child here used to format it twice, drifting).
fn spawn_error(e: &std::io::Error) -> String {
    format!(
        "cannot run tmux: {}",
        crate::util::display_safe(&e.to_string(), false)
    )
}

/// The largest payload that may travel as one literal `send-keys` command.
///
/// tmux rejects a client command that does not fit its server message
/// (`MAX_IMSGSIZE`, 16 KiB) with `command too long`, and the whole request
/// counts: the verb, `-t <target> -l --`, and the quoted payload. Measured on
/// tmux 3.5a here: a 16336-byte payload passes, 16337 fails. Older and future
/// tmux builds may budget the request differently, and a 16 KiB payload has no
/// margin at all, so anything above this much text goes through a tmux buffer
/// (`load-buffer` + `paste-buffer`), which the server reads from a file and has
/// no length limit for. Small texts keep the one cheap `send-keys` call.
const SEND_KEYS_MAX_BYTES: usize = 4000;

/// The tmux `send-keys` name for a non-character key, `None` for a key a
/// terminal cannot express.
fn key_name(key: &crate::term::Key) -> Option<String> {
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
        Key::Ctrl(ch) => return Some(format!("C-{ch}")),
        Key::Alt(key) => {
            let name = match &**key {
                Key::Char(' ') => "Space".to_string(),
                Key::Char(ch) => ch.to_string(),
                key => key_name(key)?,
            };
            return Some(format!("M-{name}"));
        }
        // A paste travels as literal text (`type_text`), never as a
        // key name.
        Key::Char(_) | Key::Unknown | Key::Paste(_) => return None,
    };
    Some(name.to_string())
}

/// Escape a key name for the `send-keys` argv. A name ending in `;` (a
/// key bound as `C-;`) loses its last character to tmux's command
/// separator (`send-keys -t T 'C-;'` types `C-`); the `\;` form is the
/// literal key in the argv parser (same rule `bind-key`'s key obeys,
/// `session::escape_return_key`).
fn escape_key_name(name: &str) -> String {
    super::session::escape_return_key(name)
}

impl Tmux {
    /// Send text (with its submitting Enter) to one pane by its
    /// immutable `pane_id` (`%N`): the text and its submitting Enter
    /// land in that exact incarnation, and a pane that no longer
    /// exists fails the tmux call instead of resolving to a
    /// successor by session name.
    pub(crate) fn send_text_to_pane(&self, pane_id: &str, text: &str) -> Result<(), String> {
        self.send_text_target(pane_id, text)
    }

    fn send_text_target(&self, target: &str, text: &str) -> Result<(), String> {
        // `type_text` strips terminal controls; a text that was only
        // controls types nothing, and pressing Enter anyway would
        // submit whatever already sits in the recipient composer.
        // Refuse here too (`send_as` checks first) so no caller can
        // turn a controls-only payload into a stray submit.
        let cleaned = crate::util::sanitize_terminal_text(text);
        if cleaned.is_empty() {
            return Err("message cannot be empty".to_string());
        }
        self.type_text_target(target, &cleaned)?;
        // A harness TUI that reads the text and the Enter in the same batch
        // can drop the Enter: the message stays parked in the composer while
        // mx reports success. Measured on codex 0.169: back-to-back text and
        // Enter lost 1 send in 6, and 5 of 13 sends parked over one session;
        // a gap of 50 ms or more never failed. Keep the two in separate
        // reads instead of letting the harness coalesce them.
        std::thread::sleep(std::time::Duration::from_millis(100));
        self.press_enter_target(target)
    }

    /// Type text into the session's pane without submitting it. A newline in
    /// the payload is pasted as one bracketed block, so a multiline prompt is
    /// not run fragment by fragment.
    ///
    /// The payload is data, not keys: it is sanitized first (shared
    /// `sanitize_terminal_text` walk), so no ESC sequence, C0/C1/DEL
    /// control or bidi control in caller text can act on the pane --
    /// in particular an embedded `ESC[201~` cannot close the outgoing
    /// bracketed paste early and let the tail through as keystrokes.
    /// `\n` survives, tab is expanded to spaces and `\r` is dropped
    /// (CRLF becomes LF; a lone CR neither submits nor fragments).
    /// Intentional control keys never travel inside text: they go
    /// through `send_key` names.
    pub(crate) fn type_text(&self, session: &str, text: &str) -> Result<(), String> {
        // send-keys addresses a pane, so target the session's active pane.
        self.type_text_target(&Self::pane_target(session)?, text)
    }

    fn type_text_target(&self, target: &str, text: &str) -> Result<(), String> {
        let cleaned = crate::util::sanitize_terminal_text(text);
        let text = cleaned.as_str();
        if text.is_empty() {
            // Nothing to type: an empty `send-keys` would still fork tmux.
            return Ok(());
        }
        // Two payloads must never travel as one literal `send-keys` command: a
        // text with a newline (each newline would become an Enter, running a
        // multiline prompt fragment by fragment) and a text too big for one
        // tmux client request (`SEND_KEYS_MAX_BYTES`). Both go through a tmux
        // buffer and are pasted into the pane in one block.
        if text.contains('\n') {
            return self.paste_text_target(target, text, true);
        }
        if text.len() > SEND_KEYS_MAX_BYTES {
            // An oversized single-line text is pasted *without* the bracketed
            // markers: it has to land exactly like the `send-keys -l` it
            // replaces, and a harness that cannot finish a bracketed paste
            // (free-pi, docs/sharp-edges.md) would park it in its composer.
            return self.paste_text_target(target, text, false);
        }
        self.send_literal(target, text)
    }

    /// Type `text` as it is. `-l` keeps key names literal, but tmux still takes
    /// a final `;` as its command separator, so that one is escaped.
    fn send_literal(&self, target: &str, text: &str) -> Result<(), String> {
        let text = Self::escape_trailing_semicolon(text);
        let out = self.run(["send-keys", "-t", target, "-l", "--", &text])?;
        if !out.status.success() {
            return Err(tmux_error("send-keys", &out));
        }
        Ok(())
    }

    /// Paste sanitized `text` into `target` through a per-call tmux buffer.
    ///
    /// `bracketed` wraps the text in the terminal's bracketed-paste markers
    /// (`paste-buffer -p`), which a multiline payload needs so the recipient
    /// takes the newlines as data instead of submitting line by line.
    ///
    /// The buffer name must be unique per call: a single process fans a
    /// broadcast out to several threads, and two concurrent pastes sharing one
    /// name would overwrite each other's buffer and then delete it out from
    /// under the other (`paste-buffer -d`), losing or corrupting a message. A
    /// per-call counter keeps every paste its own buffer while the `-d` still
    /// cleans it up after use.
    fn paste_text_target(&self, target: &str, text: &str, bracketed: bool) -> Result<(), String> {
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
            .map_err(|e| spawn_error(&e))?;
        // A text bigger than the pipe buffer blocks the writer until tmux reads
        // it, so the write runs on its own thread and `drive` keeps the
        // deadline: killing a wedged child closes the pipe and ends the write.
        // The thread drops stdin when it is done, which is the child's EOF.
        let writer = child.stdin.take().map(|mut stdin| {
            let payload = text.as_bytes().to_vec();
            std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &payload))
        });
        let loaded = drive(child).map_err(|e| format!("cannot load tmux buffer: {e}"))?;
        if !loaded.status.success() {
            return Err(tmux_error("load-buffer", &loaded));
        }
        // The child has exited, so the write has ended too. A success that did
        // not take the whole text holds a cut message.
        if let Some(Ok(Err(e))) = writer.map(std::thread::JoinHandle::join) {
            return Err(format!(
                "cannot write tmux buffer: {}",
                crate::util::display_safe(&e.to_string(), false)
            ));
        }
        let mut paste = vec!["paste-buffer", "-d"];
        if bracketed {
            paste.push("-p");
        }
        paste.push("-b");
        paste.push(buffer.as_str());
        paste.push("-t");
        paste.push(target);
        let out = self.run(paste)?;
        if !out.status.success() {
            if let Err(e) = self.run(["delete-buffer", "-b", &buffer]) {
                crate::log::warning("tmux", &format!("delete-buffer failed: {e}"));
            }
            return Err(tmux_error("paste-buffer", &out));
        }
        Ok(())
    }

    /// Submit whatever is in the session's composer. An empty composer ignores
    /// it, so this is safe as a retry.
    pub(crate) fn press_enter(&self, session: &str) -> Result<(), String> {
        let target = Self::pane_target(session)?;
        self.press_enter_target(&target)
    }

    /// `press_enter` addressed to one pane by its immutable
    /// `pane_id` (`%N`): a recovery Enter submits the located
    /// incarnation's composer, never a successor's.
    pub(crate) fn press_enter_to_pane(&self, pane_id: &str) -> Result<(), String> {
        self.press_enter_target(pane_id)
    }

    fn press_enter_target(&self, target: &str) -> Result<(), String> {
        let out = self.run(["send-keys", "-t", target, "Enter"])?;
        if !out.status.success() {
            return Err(tmux_error("send-keys Enter", &out));
        }
        Ok(())
    }

    /// Forward one decoded key to the session's pane, the way a terminal
    /// would. A printable character goes in as literal text (so a layout with
    /// dead keys still sends what the user typed); every other key uses its
    /// tmux name, escaped so a `C-;`-shaped name cannot be split by the
    /// command separator.
    pub(crate) fn send_key(&self, session: &str, key: crate::term::Key) -> Result<(), String> {
        use crate::term::Key;
        let target = Self::pane_target(session)?;
        match key {
            Key::Paste(text) => self.type_text(session, &text),
            Key::Char(ch) => {
                let mut buf = [0u8; 4];
                self.send_literal(&target, ch.encode_utf8(&mut buf))
            }
            Key::Unknown => Ok(()),
            other => {
                let Some(name) = key_name(&other) else {
                    return Ok(());
                };
                let out = self.run(["send-keys", "-t", &target, &escape_key_name(&name)])?;
                if !out.status.success() {
                    return Err(tmux_error("send-keys", &out));
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{escape_key_name, key_name};
    use crate::term::Key;

    #[test]
    fn keys_map_to_the_tmux_names_a_terminal_sends() {
        assert_eq!(key_name(&Key::Enter).as_deref(), Some("Enter"));
        assert_eq!(key_name(&Key::PageUp).as_deref(), Some("PPage"));
        assert_eq!(key_name(&Key::PageDown).as_deref(), Some("NPage"));
        assert_eq!(key_name(&Key::Backspace).as_deref(), Some("BSpace"));
        assert_eq!(key_name(&Key::BackTab).as_deref(), Some("BTab"));
        assert_eq!(key_name(&Key::CtrlC).as_deref(), Some("C-c"));
        assert_eq!(key_name(&Key::Ctrl('x')).as_deref(), Some("C-x"));
        let alt = |key| key_name(&Key::Alt(Box::new(key)));
        assert_eq!(alt(Key::Char('d')).as_deref(), Some("M-d"));
        assert_eq!(alt(Key::Enter).as_deref(), Some("M-Enter"));
        // Printable characters travel as literal text, not as a key name.
        assert_eq!(key_name(&Key::Char('a')), None);
        assert_eq!(key_name(&Key::Unknown), None);
        assert_eq!(key_name(&Key::Paste("hello".to_string())), None);
    }

    /// A key name ending in `;` (`C-;`) must reach tmux escaped: the argv
    /// parser splits a bare word-final `;` off as a command separator.
    #[test]
    fn key_names_ending_in_semicolon_are_escaped() {
        assert_eq!(escape_key_name("Enter"), "Enter");
        assert_eq!(escape_key_name("C-;"), "C-\\;");
        assert_eq!(escape_key_name(";"), "\\;");
    }
}
