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
use sys::{
    capture_termios, drain_ready, install_panic_hook, install_signal_handlers, poll_any_readable,
    poll_hung_up, poll_readable, register_restore_state, stty, stty_save, suspend_restore_state,
    tty_size, winch_pending_take, winch_pipe, SavedTermios,
};

pub(crate) struct Terminal {
    saved: String,
    /// Kernel termios captured before raw mode (TUI-01): what the
    /// signal handlers and the panic hook put back with `TCSETS` when
    /// `Drop` cannot run. `None` when the capture failed.
    saved_termios: Option<SavedTermios>,
    raw: bool,
    alt: bool,
    input: File,
    output: File,
    /// `SIGWINCH` self-pipe (TUI-04): the read end is polled beside the
    /// tty so a resize wakes `wait_readable` at once. Both ends are
    /// `None` off Linux or when the pipe could not be created.
    winch_read: Option<File>,
    winch_write: Option<File>,
    /// Set once the tty proves hung up (`poll_hung_up`) or a read fails
    /// for a reason other than would-block/interrupt: the loops check
    /// [`Terminal::input_closed`] and leave cleanly instead of spinning
    /// on empty reads (TUI-04).
    closed: std::cell::Cell<bool>,
    /// `enter_screen` wipes the display. The dashboard's cached frame then
    /// describes pixels that are no longer on screen, so the next paint must
    /// be complete instead of a diff against that frame.
    screen_reset: bool,
}

/// Bracketed paste, so the terminal marks pasted text (ESC[200~ … ESC[201~)
/// instead of delivering it as individual keystrokes. Without it, pasting a
/// sentence containing `x` or `r` could kill or restart the selected worker.
const BRACKETED_PASTE_ON: &[u8] = b"\x1b[?2004h";
/// The full leave-screen stream: bracketed paste off, attributes reset,
/// line-wrap and cursor restored, alternate screen left. One definition
/// shared by the normal path ([`Terminal::leave_screen`]) and by the
/// signal/panic restore in [`sys`], which writes it with raw `write(2)`
/// from inside a handler where the two-write version would do.
pub(super) const RESTORE_SEQ: &[u8] = b"\x1b[?2004l\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l";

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
        // Capture the kernel termios *before* anything changes it: this
        // is the state the signal handlers and panic hook restore
        // (TUI-01), independent of the `stty -g` string the normal
        // `Drop` path uses.
        let saved_termios = capture_termios(&input);
        let (winch_read, winch_write) = match winch_pipe() {
            Some((read, write)) => (Some(read), Some(write)),
            None => (None, None),
        };
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::io::AsRawFd;
            register_restore_state(
                input.as_raw_fd(),
                saved_termios.as_ref(),
                winch_write.as_ref().map(std::os::fd::AsRawFd::as_raw_fd),
            );
            if !install_signal_handlers(winch_write.as_ref().map(std::os::fd::AsRawFd::as_raw_fd)) {
                crate::log::warning(
                    "term",
                    "cannot install terminal signal handlers; tty will not be restored on SIGINT/SIGTERM/SIGHUP",
                );
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            // No signal handlers off Linux (documented platform limit);
            // the panic hook below still restores the screen escapes.
            use std::os::unix::io::AsRawFd;
            register_restore_state(input.as_raw_fd(), saved_termios.as_ref(), None);
        }
        install_panic_hook();
        let mut term = Terminal {
            saved,
            saved_termios,
            raw: false,
            alt: false,
            input,
            output,
            winch_read,
            winch_write,
            closed: std::cell::Cell::new(false),
            screen_reset: false,
        };
        term.enter_screen();
        // Until the drop, `tmux attach` included: tmux owns the screen then,
        // and a line on stderr would spoil its picture as well.
        crate::log::set_screen_taken(true);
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
        let _ = out.write_all(RESTORE_SEQ);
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
                &format!("cannot enter raw mode (stty failed: {e}); tty stays cooked"),
            );
            return;
        }
        self.raw = true;
    }

    /// Wait until the tty has input, the window was resized, the tty
    /// hung up, or `timeout` elapses. Returns true when there is
    /// something to notice (so the caller may `read_input` without
    /// blocking, or check [`Terminal::input_closed`]).
    ///
    /// TUI-04: on Linux the wait polls the tty *and* the `SIGWINCH`
    /// self-pipe, so a resize wakes the loop immediately instead of at
    /// the dashboard's 1 s tick cap (that cap remains as the safety
    /// net for a signal that lands while drawing, covered here by the
    /// pending flag, and off Linux). A hangup also wakes the wait and
    /// latches `closed`.
    pub(crate) fn wait_readable(&self, timeout: std::time::Duration) -> bool {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::io::AsRawFd;
            if winch_pending_take() {
                self.drain_winch_pipe();
                return true;
            }
            let fd = self.input.as_raw_fd();
            let mut fds = vec![fd];
            if let Some(read) = &self.winch_read {
                fds.push(read.as_raw_fd());
            }
            let ready = poll_any_readable(&fds, timeout);
            if poll_hung_up(fd) {
                self.closed.set(true);
            }
            if let Some(read) = &self.winch_read {
                if poll_readable(read.as_raw_fd(), std::time::Duration::ZERO) {
                    drain_ready(read, 4096);
                }
            }
            ready || self.closed.get()
        }
        #[cfg(not(target_os = "linux"))]
        {
            // No poll off Linux: sleeping out the timeout is the same
            // contract `poll` gives (wait, then read), where returning
            // at once would busy-spin the dashboard loop.
            std::thread::sleep(timeout);
            true
        }
    }

    /// Throw away the `SIGWINCH` self-pipe bytes already queued.
    #[cfg(target_os = "linux")]
    fn drain_winch_pipe(&self) {
        if let Some(read) = &self.winch_read {
            drain_ready(read, 4096);
        }
    }

    /// Whether the tty is provably gone: a hangup/error in `poll`
    /// revents, or a read error other than would-block/interruption.
    /// Loops check this after [`Terminal::read_input`] and exit
    /// cleanly; without it a dead tty spins the loop on empty reads
    /// forever (TUI-04).
    pub(crate) fn input_closed(&self) -> bool {
        self.closed.get()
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
        // Nothing left to restore while the attach child owns the tty:
        // withdraw the signal/panic restore target until `resume`.
        suspend_restore_state();
    }

    pub(crate) fn resume(&mut self) {
        self.enter_screen();
        self.enter_raw();
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::io::AsRawFd;
            register_restore_state(
                self.input.as_raw_fd(),
                self.saved_termios.as_ref(),
                self.winch_write
                    .as_ref()
                    .map(std::os::fd::AsRawFd::as_raw_fd),
            );
        }
        #[cfg(not(target_os = "linux"))]
        {
            use std::os::unix::io::AsRawFd;
            register_restore_state(self.input.as_raw_fd(), self.saved_termios.as_ref(), None);
        }
    }

    /// Erase the screen and home the cursor: the whole-screen form of what
    /// `tui::paint` writes row by row. The caller must drop its
    /// cached frame (`paint`'s `prev`) whenever this is used, so the next
    /// frame is painted in full; a diff against the stale frame would redraw
    /// only the rows that happen to differ and leave the rest of the cleared
    /// screen empty.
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

    /// One non-blocking read. An empty result is *not* proof of EOF:
    /// with `min 0 time 0` a read with nothing queued also returns 0.
    /// Hangup is proven by `poll` (`poll_hung_up`, probed here on the
    /// 0-byte path and in `wait_readable`) or by a read error other
    /// than would-block/interrupted; either latches
    /// [`Terminal::input_closed`] so the caller can leave cleanly.
    pub(crate) fn read_input(&mut self) -> Vec<u8> {
        #[cfg(target_os = "linux")]
        let fd = {
            use std::os::unix::io::AsRawFd;
            self.input.as_raw_fd()
        };
        let mut buf = [0u8; 4096];
        match self.input.read(&mut buf) {
            Ok(0) => {
                #[cfg(target_os = "linux")]
                if poll_hung_up(fd) {
                    self.closed.set(true);
                }
                Vec::new()
            }
            Ok(n) => buf[..n].to_vec(),
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::Interrupted =>
            {
                Vec::new()
            }
            Err(_) => {
                self.closed.set(true);
                Vec::new()
            }
        }
    }

    pub(crate) fn draw(&mut self, frame: &str) -> io::Result<()> {
        self.output.write_all(frame.as_bytes())?;
        self.output.flush()
    }

    /// Window size as `(cols, rows)`. Reads it with the `TIOCGWINSZ` ioctl on
    /// the tty fd; when that fails, falls back to `COLUMNS`/`LINES`, then
    /// `(100, 30)`. A zero row or column is rejected at every step
    /// (TUI-04): the ioctl path already refused it (see `winsize_dims`
    /// in [`sys`]), and the environment fallback now refuses `0` too
    /// instead of handing the painter a zero-width frame.
    pub(crate) fn size(&self) -> (usize, usize) {
        if let Some((cols, rows)) = tty_size(&self.input) {
            return (cols, rows);
        }
        let cols = env_dim_or(std::env::var("COLUMNS").ok(), 100);
        let rows = env_dim_or(std::env::var("LINES").ok(), 30);
        (cols, rows)
    }
}

/// The environment fallback for one dimension: the parsed value when
/// it is a positive number, else `fallback`. Bare `0` (TUI-04: a
/// `COLUMNS=0`/`LINES=0` export used to be accepted here despite the
/// documented zero rejection) and unparseable values both fall back.
/// Pure, so it is pinned by unit tests without touching the process
/// environment.
fn env_dim_or(value: Option<String>, fallback: usize) -> usize {
    value
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(fallback)
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.leave_raw();
        if self.alt {
            self.leave_screen();
        }
        crate::log::set_screen_taken(false);
        // The normal restore is done; forget the signal/panic restore
        // target so nothing can write to this fd number after reuse.
        // (In the `panic = "abort"` profile this `Drop` never runs —
        // that path is the panic hook's and the handlers'.)
        sys::clear_restore_state();
    }
}

#[cfg(test)]
mod tests {
    use super::env_dim_or;

    #[test]
    fn env_dim_refuses_zero_and_garbage() {
        assert_eq!(env_dim_or(Some("80".to_string()), 100), 80);
        assert_eq!(env_dim_or(Some("0".to_string()), 100), 100);
        assert_eq!(env_dim_or(Some("0".to_string()), 30), 30);
        assert_eq!(env_dim_or(Some("abc".to_string()), 100), 100);
        assert_eq!(env_dim_or(Some("-1".to_string()), 100), 100);
        assert_eq!(env_dim_or(None, 30), 30);
    }
}
