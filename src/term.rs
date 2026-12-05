use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

pub struct Terminal {
    saved: String,
    raw: bool,
    alt: bool,
    input: File,
    output: File,
}

/// Bracketed paste, so the terminal marks pasted text (ESC[200~ … ESC[201~)
/// instead of delivering it as individual keystrokes. Without it, pasting a
/// sentence containing `x` or `r` could kill or restart the selected worker.
const BRACKETED_PASTE_ON: &[u8] = b"\x1b[?2004h";
const BRACKETED_PASTE_OFF: &[u8] = b"\x1b[?2004l";

impl Terminal {
    pub fn new() -> Result<Terminal, String> {
        let input = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|e| format!("mx needs an interactive terminal: {}", e))?;
        let output = input
            .try_clone()
            .map_err(|e| format!("cannot open terminal output: {}", e))?;
        let saved = stty_save().unwrap_or_default();
        let mut term = Terminal {
            saved,
            raw: false,
            alt: false,
            input,
            output,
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
    pub fn enter_raw(&mut self) {
        if self.raw {
            return;
        }
        if let Err(e) = stty(&["raw", "-echo", "min", "0", "time", "0"]) {
            crate::log::warning(
                "term",
                &format!("cannot enter raw mode (stty failed: {}); tty stays cooked", e),
            );
            return;
        }
        self.raw = true;
    }

    /// Wait until the tty has input, or `timeout` elapses. Returns true when
    /// input is ready (so the caller may `read_input` without blocking).
    pub fn wait_readable(&self, timeout: std::time::Duration) -> bool {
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

    pub fn leave_raw(&mut self) {
        if !self.raw {
            return;
        }
        if !self.saved.is_empty() {
            let _ = stty(&[&self.saved]);
        } else {
            let _ = stty(&["sane"]);
        }
        self.raw = false;
    }

    /// Restore the terminal before handing it to `tmux attach`.
    pub fn suspend(&mut self) {
        self.leave_raw();
        self.leave_screen();
    }

    pub fn resume(&mut self) {
        self.enter_screen();
        self.enter_raw();
    }

    /// Erase the screen and home the cursor, matching what
    /// [`crate::tui::render`] emits when `full_clear` is true: the caller must
    /// forget its cached frame whenever this is used, or the next diff would
    /// be drawn against content that is no longer on screen.
    pub fn clear_screen(&mut self) -> io::Result<()> {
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
    pub fn flush_pending(&mut self) -> io::Result<()> {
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

    pub fn read_input(&mut self) -> Vec<u8> {
        let mut buf = [0u8; 4096];
        match self.input.read(&mut buf) {
            Ok(0) | Err(_) => Vec::new(),
            Ok(n) => buf[..n].to_vec(),
        }
    }

    pub fn draw(&mut self, frame: &str) -> io::Result<()> {
        self.output.write_all(frame.as_bytes())?;
        self.output.flush()
    }

    /// Window size as `(cols, rows)`. Reads it with the `TIOCGWINSZ` ioctl on
    /// the tty fd; when that fails, falls back to `COLUMNS`/`LINES`, then
    /// `(100, 30)`. A zero row or column is rejected.
    pub fn size(&self) -> (usize, usize) {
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

fn stty(args: &[&str]) -> io::Result<()> {
    let tty = File::open("/dev/tty").ok();
    let mut cmd = Command::new("stty");
    cmd.args(args).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(tty) = tty {
        cmd.stdin(Stdio::from(tty));
    }
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("stty failed"))
    }
}

fn stty_save() -> Option<String> {
    let tty = File::open("/dev/tty").ok()?;
    let out = Command::new("stty")
        .arg("-g")
        .stdin(Stdio::from(tty))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Reject a zero row or column, as `stty size` used to. Pure, so it can be
/// tested without a tty. Returns `(cols, rows)`.
fn winsize_dims(ws_row: u16, ws_col: u16) -> Option<(usize, usize)> {
    if ws_row == 0 || ws_col == 0 {
        None
    } else {
        Some((ws_col as usize, ws_row as usize))
    }
}

#[cfg(target_os = "linux")]
const TIOCGWINSZ: core::ffi::c_ulong = 0x5413;

#[cfg(target_os = "linux")]
#[repr(C)]
struct Winsize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn ioctl(fd: core::ffi::c_int, request: core::ffi::c_ulong, ...) -> core::ffi::c_int;
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct PollFd {
    fd: core::ffi::c_int,
    events: core::ffi::c_short,
    revents: core::ffi::c_short,
}

#[cfg(target_os = "linux")]
const POLLIN: core::ffi::c_short = 0x001;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn poll(
        fds: *mut PollFd,
        nfds: core::ffi::c_ulong,
        timeout: core::ffi::c_int,
    ) -> core::ffi::c_int;
}

/// True when `fd` has input ready within `timeout`, false on timeout or error.
#[cfg(target_os = "linux")]
fn poll_readable(fd: core::ffi::c_int, timeout: std::time::Duration) -> bool {
    let millis = timeout.as_millis();
    let timeout_ms: core::ffi::c_int = if millis > core::ffi::c_int::MAX as u128 {
        core::ffi::c_int::MAX
    } else {
        millis as core::ffi::c_int
    };
    let mut pfd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    let rc = unsafe { poll(&mut pfd, 1, timeout_ms) };
    rc > 0 && (pfd.revents & POLLIN) != 0
}

/// Upper bound on what [`Terminal::flush_pending`] will copy out of the tty.
const FLUSH_PENDING_MAX: usize = 8 * 1024;

/// Collect the bytes readable on `input` right now, at most `max`, stopping at
/// the first would-block or EOF so a slow terminal can never stall the caller.
#[cfg(target_os = "linux")]
fn drain_ready(mut input: &File, max: usize) -> Vec<u8> {
    use std::os::unix::io::AsRawFd;
    let fd = input.as_raw_fd();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while out.len() < max {
        if !poll_readable(fd, std::time::Duration::ZERO) {
            break;
        }
        let want = (max - out.len()).min(buf.len());
        match input.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
fn drain_ready(_input: &File, _max: usize) -> Vec<u8> {
    Vec::new()
}

/// Drop DEC private mode set/reset sequences (`ESC[?...h` / `ESC[?...l`) from
/// `bytes`, so echoing pending input back to the tty cannot reactivate a mouse
/// or paste mode the dashboard disabled. Every other byte — mouse reports
/// (final byte `M`/`m`), ordinary keys, incomplete sequences — passes through
/// unchanged.
fn strip_private_modes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b
            && i + 2 < bytes.len()
            && bytes[i + 1] == b'['
            && bytes[i + 2] == b'?'
        {
            // Parameter and intermediate bytes run until the final byte.
            let mut j = i + 3;
            while j < bytes.len() && (0x20..=0x3f).contains(&bytes[j]) {
                j += 1;
            }
            // A complete `h`/`l` toggle is dropped whole; anything else (an
            // unfinished sequence, or a report ending in another byte) is kept.
            if j < bytes.len() && (bytes[j] == b'h' || bytes[j] == b'l') {
                i = j + 1;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[cfg(target_os = "linux")]
fn tty_size(input: &File) -> Option<(usize, usize)> {
    use std::os::unix::io::AsRawFd;
    let mut ws = Winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe { ioctl(input.as_raw_fd(), TIOCGWINSZ, &mut ws) };
    if rc != 0 {
        return None;
    }
    winsize_dims(ws.ws_row, ws.ws_col)
}

#[cfg(not(target_os = "linux"))]
fn tty_size(_input: &File) -> Option<(usize, usize)> {
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Esc,
    Tab,
    BackTab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Backspace,
    Delete,
    CtrlC,
    CtrlS,
    CtrlU,
    CtrlW,
    CtrlA,
    CtrlE,
    /// Any other control byte: the preview forwards it as `C-x`, so a
    /// session can receive the keys a terminal would send.
    Ctrl(char),
    Unknown,
}

#[derive(Default)]
pub struct KeyParser {
    buf: Vec<u8>,
    /// Inside a bracketed paste: drop every byte until ESC[201~. Bounded by
    /// [`PASTE_MAX`], because a start marker whose end never arrives (a paste
    /// cut by a suspend/resume) would otherwise mute the keyboard for good.
    pasting: bool,
    /// Bytes dropped since the paste started, for that bound.
    pasted: usize,
    /// A bare `ESC[` held over from the previous read, waiting to see whether
    /// the next read completes a sequence split across reads (`ESC[` then `A`
    /// reassembling into `Up`). One read only: a stray introducer falls back
    /// to parking so it can't swallow the next key.
    held_csi: bool,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
/// A paste longer than this without its end marker is abandoned: no real
/// paste is this big, and staying muted is worse than resuming mid-stream.
const PASTE_MAX: usize = 1 << 20;

impl KeyParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Key> {
        self.buf.extend_from_slice(bytes);
        let mut keys = Vec::new();
        loop {
            match self.next_key() {
                Some(Ok(key)) => keys.push(key),
                Some(Err(())) => {}
                None => break,
            }
        }
        keys
    }

    fn next_key(&mut self) -> Option<Result<Key, ()>> {
        if self.buf.is_empty() {
            return None;
        }
        if self.pasting {
            return self.consume_paste();
        }
        // A bracketed paste starts with ESC[200~. Wait for a split marker
        // instead of treating its prefix as Escape and the rest as commands.
        // A bare `ESC[` (len 2) is excluded: it is the introducer of every
        // CSI, and parking it here would let the next read's first byte
        // terminate it — the freeze where `q` stopped quitting.
        if self.buf.len() > 2
            && self.buf.len() < PASTE_START.len()
            && PASTE_START.starts_with(&self.buf)
        {
            return None;
        }
        if self.buf.starts_with(PASTE_START) {
            self.buf.drain(..PASTE_START.len());
            self.pasting = true;
            self.held_csi = false;
            return self.consume_paste();
        }
        let b = self.buf[0];
        if b == 0x1b {
            if self.buf.len() == 1 {
                self.buf.remove(0);
                return Some(Ok(Key::Esc));
            }
            if self.buf[1] == b'[' {
                // A bare introducer held from the previous read: this read's
                // first byte decides. A recognised sequence with no parameters
                // (`ESC[A` -> Up) reassembles; anything else means the
                // introducer was stray, so drop the ESC and re-parse from the
                // `[` — a following `q` still reaches the dashboard.
                if self.held_csi {
                    self.held_csi = false;
                    if self.buf.len() == 2 {
                        // No new byte yet: keep holding for one more read.
                        self.held_csi = true;
                        return None;
                    }
                    let b2 = self.buf[2];
                    if (0x40..=0x7e).contains(&b2) {
                        let key = map_csi(&self.buf[2..3]);
                        if !matches!(key, Key::Unknown) {
                            self.buf.drain(..3);
                            return Some(Ok(key));
                        }
                        // Stray introducer: drop the ESC and re-parse from the
                        // `[` now, so a following `q` is delivered this read.
                        self.buf.remove(0);
                        return self.next_key();
                    }
                    // A parameter or intermediate byte: a real sequence being
                    // typed, fall through to the normal scan below.
                }
                // Parameter and intermediate bytes (0x20..=0x3f) may repeat;
                // the first byte in 0x40..=0x7e is the final byte.
                let mut i = 2;
                while i < self.buf.len() {
                    let b = self.buf[i];
                    if (0x40..=0x7e).contains(&b) {
                        let seq = self.buf[2..=i].to_vec();
                        self.buf.drain(..=i);
                        return Some(Ok(map_csi(&seq)));
                    }
                    // A byte that cannot continue a CSI sequence means the
                    // introducer was stray (a mouse report's tail, an escape
                    // the terminal sent while we were away). Drop the ESC and
                    // re-parse from the next byte, so a following `q` still
                    // reaches the dashboard.
                    if !matches!(b, b'0'..=b'?') {
                        self.buf.remove(0);
                        return Some(Ok(Key::Esc));
                    }
                    i += 1;
                }
                // No final byte yet. A bare `ESC[` with nothing after it is held
                // (not parked) for one read, so a sequence split across reads
                // reassembles. If the next read doesn't complete a recognised
                // sequence, the held_csi fallback above parks it — a stray
                // introducer then can't freeze the dashboard with no way to quit.
                if self.buf.len() == 2 {
                    self.held_csi = true;
                    return None;
                }
                // A real sequence split across reads: wait for the rest.
                if self.buf.len() > 32 {
                    self.buf.clear();
                }
                return None;
            }
            if self.buf[1] == b'O' {
                if self.buf.len() < 3 {
                    return None;
                }
                let key = match self.buf[2] {
                    b'A' => Key::Up,
                    b'B' => Key::Down,
                    b'C' => Key::Right,
                    b'D' => Key::Left,
                    b'H' => Key::Home,
                    b'F' => Key::End,
                    _ => Key::Unknown,
                };
                self.buf.drain(..3);
                return Some(Ok(key));
            }
            self.buf.remove(0);
            return Some(Ok(Key::Esc));
        }
        if b == b'\r' || b == b'\n' {
            self.buf.remove(0);
            return Some(Ok(Key::Enter));
        }
        if b == b'\t' {
            self.buf.remove(0);
            return Some(Ok(Key::Tab));
        }
        if b == 0x7f || b == 0x08 {
            self.buf.remove(0);
            return Some(Ok(Key::Backspace));
        }
        if b < 0x20 {
            self.buf.remove(0);
            let key = match b {
                // Named variants for the control bytes the dashboard matches on
                // directly; they shadow the generic range fallback below (which
                // would otherwise yield Ctrl('c'), Ctrl('s'), ... instead).
                0x13 => Key::CtrlS,
                0x03 => Key::CtrlC,
                0x01 => Key::CtrlA,
                0x05 => Key::CtrlE,
                0x15 => Key::CtrlU,
                0x17 => Key::CtrlW,
                0x00 => Key::Ctrl(' '),
                // Fallback for every other control byte in 0x02..=0x1a.
                0x02..=0x1a => Key::Ctrl((b - 1 + b'a') as char),
                0x1c..=0x1f => Key::Ctrl((b + 0x40) as char),
                _ => Key::Unknown,
            };
            return Some(Ok(key));
        }
        let len = utf8_len(b);
        if self.buf.len() < len {
            return None;
        }
        let bytes = self.buf[..len].to_vec();
        match std::str::from_utf8(&bytes) {
            Ok(s) => {
                let ch = s.chars().next().unwrap_or('?');
                self.buf.drain(..len);
                Some(Ok(Key::Char(ch)))
            }
            Err(_) => {
                self.buf.remove(0);
                Some(Err(()))
            }
        }
    }

    /// Discard pasted bytes, keeping only a possible partial end marker so a
    /// paste split across two reads is still recognised.
    fn consume_paste(&mut self) -> Option<Result<Key, ()>> {
        if let Some(pos) = find_bytes(&self.buf, PASTE_END) {
            self.buf.drain(..pos + PASTE_END.len());
            self.pasting = false;
            self.pasted = 0;
            return Some(Err(()));
        }
        self.pasted += self.buf.len();
        if self.pasted >= PASTE_MAX {
            self.buf.clear();
            self.pasting = false;
            self.pasted = 0;
            return Some(Err(()));
        }
        let keep = (1..PASTE_END.len())
            .rev()
            .find(|n| self.buf.len() >= *n && self.buf.ends_with(&PASTE_END[..*n]))
            .unwrap_or(0);
        self.buf.drain(..self.buf.len() - keep);
        None
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

fn map_csi(seq: &[u8]) -> Key {
    let s = String::from_utf8_lossy(seq);
    let final_byte = seq.last().copied().unwrap_or(0);
    match final_byte {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'H' => Key::Home,
        b'F' => Key::End,
        b'Z' => Key::BackTab,
        b'~' => {
            let num: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
            match num.as_str() {
                "1" | "7" => Key::Home,
                "3" => Key::Delete,
                "4" | "8" => Key::End,
                "5" => Key::PageUp,
                "6" => Key::PageDown,
                _ => Key::Unknown,
            }
        }
        _ => Key::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arrows_and_utf8() {
        let mut p = KeyParser::default();
        let keys = p.push(b"\x1b[A\x1b[B\xc3\xa9");
        assert_eq!(keys, vec![Key::Up, Key::Down, Key::Char('é')]);
    }

    #[test]
    fn parses_split_utf8() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\xc3").is_empty());
        assert_eq!(p.push(b"\xa9"), vec![Key::Char('é')]);
    }

    #[test]
    fn bracketed_paste_is_ignored_as_a_whole() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b[200~").is_empty());
        assert!(p.push(b"delete xXr q\nsecond line").is_empty());
        assert!(p.push(b"\x1b[201~").is_empty());
        // Normal keys after the paste still work.
        assert_eq!(p.push(b"j"), vec![Key::Char('j')]);
    }

    #[test]
    fn bracketed_paste_markers_split_between_reads() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b[20").is_empty());
        assert!(p.push(b"0~rest\x1b[2").is_empty());
        assert!(p.push(b"01~").is_empty());
        assert_eq!(p.push(b"k"), vec![Key::Char('k')]);
    }

    #[test]
    fn paste_bytes_do_not_become_commands() {
        let mut p = KeyParser::default();
        let keys = p.push(b"\x1b[200~x X r d q\x1b[201~");
        assert!(keys.is_empty());
    }

    #[test]
    fn a_stray_csi_does_not_swallow_the_next_key() {
        let mut p = KeyParser::default();
        // A mouse report or an escape left by a tmux attach: the sequence has
        // no final byte, so the old parser parked the whole buffer and every
        // later key, `q` included, was lost.
        let keys = p.push(b"\x1b[?1000;1;1M");
        assert_eq!(keys, vec![Key::Unknown]);
        assert_eq!(p.push(b"q"), vec![Key::Char('q')]);
    }

    #[test]
    fn a_q_after_a_parked_csi_still_quits() {
        let mut p = KeyParser::default();
        // The freeze: a stray introducer with no final byte parks in the
        // buffer; the user's `q` lands in the next read. `q` is 0x71, a
        // valid CSI final byte, so the old parser ate it as the sequence's
        // terminator and the dashboard never saw the quit.
        assert!(p.push(b"\x1b[").is_empty());
        assert_eq!(p.push(b"q"), vec![Key::Char('['), Key::Char('q')]);
    }

    #[test]
    fn a_csi_split_across_reads_reassembles() {
        let mut p = KeyParser::default();
        // `ESC[` in one read, `A` in the next: the held introducer pairs with
        // the final byte instead of degrading into two characters.
        assert!(p.push(b"\x1b[").is_empty());
        assert_eq!(p.push(b"A"), vec![Key::Up]);
        // A parameter byte also continues the held sequence.
        assert!(p.push(b"\x1b[").is_empty());
        assert_eq!(p.push(b"3~"), vec![Key::Delete]);
    }

    #[test]
    fn an_unfinished_paste_stops_muting_the_keyboard() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b[200~").is_empty());
        // The end marker never comes (paste cut by a suspend/resume). Past
        // the bound the parser gives up instead of dropping every keystroke.
        assert!(p.push(&vec![b'x'; PASTE_MAX]).is_empty());
        assert_eq!(p.push(b"q"), vec![Key::Char('q')]);
    }

    #[test]
    fn strip_private_modes_drops_only_mode_toggles() {
        // Mode set/reset sequences are removed so echoing them can't reactivate
        // a mouse or paste mode.
        assert_eq!(
            strip_private_modes(b"\x1b[?1000h\x1b[?2004l"),
            b"".to_vec()
        );
        assert_eq!(
            strip_private_modes(b"a\x1b[?2004h b"),
            b"a b".to_vec()
        );
        // A mouse report ends in `M`, not a mode toggle: it passes through.
        assert_eq!(
            strip_private_modes(b"\x1b[?1000;1;1M"),
            b"\x1b[?1000;1;1M".to_vec()
        );
        // Ordinary keys and an unfinished sequence are untouched.
        assert_eq!(strip_private_modes(b"qjx"), b"qjx".to_vec());
        assert_eq!(strip_private_modes(b"\x1b[?100"), b"\x1b[?100".to_vec());
    }

    #[test]
    fn winsize_rejects_zero_rows_or_cols() {
        assert_eq!(winsize_dims(30, 100), Some((100, 30)));
        assert_eq!(winsize_dims(0, 100), None);
        assert_eq!(winsize_dims(30, 0), None);
        assert_eq!(winsize_dims(0, 0), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wait_readable_reflects_pipe_input() {
        use std::io::Write as _;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let mut fds = [0i32; 2];
        let rc = unsafe { pipe(fds.as_mut_ptr()) };
        assert_eq!(rc, 0, "pipe(2) failed");
        let (read_fd, write_fd) = (fds[0], fds[1]);

        // Empty pipe, zero timeout: nothing to read.
        assert!(!poll_readable(read_fd, std::time::Duration::ZERO));

        // After a write the read end reports readable.
        let mut writer = unsafe { File::from_raw_fd(write_fd) };
        writer.write_all(b"x").unwrap();
        assert!(poll_readable(
            read_fd,
            std::time::Duration::from_millis(100)
        ));
        drop(writer);

        // Read end is drained and at EOF; a zero timeout stays false.
        let mut reader = unsafe { File::from_raw_fd(read_fd) };
        let mut buf = [0u8; 8];
        let _ = reader.read(&mut buf);
        assert!(!poll_readable(
            reader.as_raw_fd(),
            std::time::Duration::ZERO
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn flush_pending_drains_and_echoes() {
        use std::io::Write as _;
        use std::os::unix::io::FromRawFd;

        let mut fds = [0i32; 2];
        let rc = unsafe { pipe(fds.as_mut_ptr()) };
        assert_eq!(rc, 0, "pipe(2) failed");
        let (read_fd, write_fd) = (fds[0], fds[1]);

        let mut writer = unsafe { File::from_raw_fd(write_fd) };
        // An X10 mouse report: exactly the stray bytes a tmux attach leaves.
        writer.write_all(b"\x1b[?1000;1;1M").unwrap();

        let reader = unsafe { File::from_raw_fd(read_fd) };
        assert_eq!(drain_ready(&reader, FLUSH_PENDING_MAX), b"\x1b[?1000;1;1M");
        // Nothing left, so a second drain must not invent bytes.
        assert!(drain_ready(&reader, FLUSH_PENDING_MAX).is_empty());

        drop(writer);
    }

    #[cfg(target_os = "linux")]
    unsafe extern "C" {
        fn pipe(fds: *mut core::ffi::c_int) -> core::ffi::c_int;
    }
}
