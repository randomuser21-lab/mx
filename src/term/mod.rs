//! Terminal control: raw mode, alternate screen, non-blocking input and frame
//! drawing. The byte-level plumbing lives in [`sys`], stray-byte handling in
//! [`flush`], and the key model in [`key`].

mod flush;
mod key;
mod sys;

pub(crate) use key::{Key, KeyParser};

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};

use flush::{strip_private_modes, FLUSH_PENDING_MAX};
use sys::{drain_ready, poll_readable, stty, stty_save, tty_size};

pub(crate) struct Terminal {
    saved: String,
    raw: bool,
    alt: bool,
    input: File,
    output: File,
    /// `enter_screen` wipes the display. The dashboard's cached frame then
    /// describes pixels that are no longer on screen, so the next paint must
    /// be complete instead of a diff against that frame.
    screen_reset: bool,
}

/// Bracketed paste, so the terminal marks pasted text (ESC[200~ … ESC[201~)
/// instead of delivering it as individual keystrokes. Without it, pasting a
/// sentence containing `x` or `r` could kill or restart the selected worker.
const BRACKETED_PASTE_ON: &[u8] = b"\x1b[?2004h";
const BRACKETED_PASTE_OFF: &[u8] = b"\x1b[?2004l";

impl Terminal {
    pub(crate) fn new() -> Result<Terminal, String> {
        let input = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|e| format!("mx needs an interactive terminal: {e}"))?;
        let output = input
            .try_clone()
            .map_err(|e| format!("cannot open terminal output: {e}"))?;
        let saved = stty_save().unwrap_or_default();
        let mut term = Terminal {
            saved,
            raw: false,
            alt: false,
            input,
            output,
            screen_reset: false,
        };
        term.enter_screen();
        term.enter_raw();
        Ok(term)
    }

    fn enter_screen(&mut self) {
        let out = &mut self.output;
        let _ = out.write_all(b"\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[2J\x1b[H\x1b[0m");
        let _ = out.write_all(BRACKETED_PASTE_ON);
        let _ = out.flush();
        self.alt = true;
        self.screen_reset = true;
    }

    /// True once the screen was wiped behind the paint cache's back, e.g. by
    /// [`Terminal::resume`] after `tmux attach`. Consumed by the draw loop,
    /// which drops the cached frame so the next paint covers every row.
    pub(crate) fn take_screen_reset(&mut self) -> bool {
        std::mem::take(&mut self.screen_reset)
    }

    fn leave_screen(&mut self) {
        let out = &mut self.output;
        let _ = out.write_all(BRACKETED_PASTE_OFF);
        let _ = out.write_all(b"\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
        self.alt = false;
    }

    /// Put the tty in raw mode with a non-blocking read: `min 0 time 0` makes
    /// `read` return immediately instead of sleeping, so the dashboard decides
    /// when to wait via [`Terminal::wait_readable`].
    pub(crate) fn enter_raw(&mut self) {
        if self.raw {
            return;
        }
        if let Err(e) = stty(&["raw", "-echo", "min", "0", "time", "0"]) {
            crate::log::warning(
                "term",
                &format!(
                    "cannot enter raw mode (stty failed: {e}); tty stays cooked"
                ),
            );
            return;
        }
        self.raw = true;
    }

    /// Wait until the tty has input, or `timeout` elapses. Returns true when
    /// input is ready (so the caller may `read_input` without blocking).
    pub(crate) fn wait_readable(&self, timeout: std::time::Duration) -> bool {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::io::AsRawFd;
            let fd = self.input.as_raw_fd();
            poll_readable(fd, timeout)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = timeout;
            true
        }
    }

    pub(crate) fn leave_raw(&mut self) {
        if !self.raw {
            return;
        }
        if self.saved.is_empty() {
            let _ = stty(&["sane"]);
        } else {
            let _ = stty(&[&self.saved]);
        }
        self.raw = false;
    }

    /// Restore the terminal before handing it to `tmux attach`.
    pub(crate) fn suspend(&mut self) {
        self.leave_raw();
        self.leave_screen();
    }

    pub(crate) fn resume(&mut self) {
        self.enter_screen();
        self.enter_raw();
    }

    /// Erase the screen and home the cursor, matching what
    /// [`crate::tui::render`] emits when `full_clear` is true: the caller must
    /// forget its cached frame whenever this is used, or the next diff would
    /// be drawn against content that is no longer on screen.
    pub(crate) fn clear_screen(&mut self) -> io::Result<()> {
        self.output.write_all(b"\x1b[2J\x1b[H\x1b[0m")?;
        self.output.flush()
    }

    /// Echo back stray bytes sitting in the tty buffer — a mouse report
    /// (`\x1b[?1000`), a wheel sequence or a pasted escape delivered while we
    /// were away, e.g. across a `tmux attach` in [`Terminal::resume`]. Left
    /// there they would be parsed as key presses and look like commands firing
    /// by themselves. Reads at most 8 KiB, then stops. DEC private mode
    /// toggles (`ESC[?...h/l`) are stripped first: echoing one back would
    /// reactivate a mouse or paste mode the dashboard turned off.
    pub(crate) fn flush_pending(&mut self) -> io::Result<()> {
        let pending = drain_ready(&self.input, FLUSH_PENDING_MAX);
        if pending.is_empty() {
            return Ok(());
        }
        let filtered = strip_private_modes(&pending);
        if filtered.is_empty() {
            return Ok(());
        }
        self.output.write_all(&filtered)?;
        self.output.flush()
    }

    pub(crate) fn read_input(&mut self) -> Vec<u8> {
        let mut buf = [0u8; 4096];
        match self.input.read(&mut buf) {
            Ok(0) | Err(_) => Vec::new(),
            Ok(n) => buf[..n].to_vec(),
        }
    }

    pub(crate) fn draw(&mut self, frame: &str) -> io::Result<()> {
        self.output.write_all(frame.as_bytes())?;
        self.output.flush()
    }

    /// Window size as `(cols, rows)`. Reads it with the `TIOCGWINSZ` ioctl on
    /// the tty fd; when that fails, falls back to `COLUMNS`/`LINES`, then
    /// `(100, 30)`. A zero row or column is rejected.
    pub(crate) fn size(&self) -> (usize, usize) {
        if let Some((cols, rows)) = tty_size(&self.input) {
            return (cols, rows);
        }
        let cols = std::env::var("COLUMNS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100usize);
        let rows = std::env::var("LINES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(30usize);
        (cols, rows)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.leave_raw();
        if self.alt {
            self.leave_screen();
        }
    }
}
