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
        let _ = out.write_all(
            b"\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[2J\x1b[H\x1b[0m",
        );
        let _ = out.flush();
        self.alt = true;
    }

    fn leave_screen(&mut self) {
        let out = &mut self.output;
        let _ = out.write_all(b"\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
        self.alt = false;
    }

    pub fn enter_raw(&mut self) {
        if self.raw {
            return;
        }
        let _ = stty(&["raw", "-echo", "min", "0", "time", "1"]);
        self.raw = true;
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

    pub fn size(&self) -> (usize, usize) {
        if let Some((r, c)) = stty_size() {
            return (c, r);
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
        Err(io::Error::new(io::ErrorKind::Other, "stty failed"))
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

fn stty_size() -> Option<(usize, usize)> {
    let tty = File::open("/dev/tty").ok()?;
    let out = Command::new("stty")
        .arg("size")
        .stdin(Stdio::from(tty))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let mut parts = s.split_whitespace();
    let rows: usize = parts.next()?.parse().ok()?;
    let cols: usize = parts.next()?.parse().ok()?;
    if cols == 0 || rows == 0 {
        None
    } else {
        Some((rows, cols))
    }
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
    CtrlK,
    CtrlA,
    CtrlE,
    CtrlL,
    Unknown,
}

#[derive(Default)]
pub struct KeyParser {
    buf: Vec<u8>,
}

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
        let b = self.buf[0];
        if b == 0x1b {
            if self.buf.len() == 1 {
                self.buf.remove(0);
                return Some(Ok(Key::Esc));
            }
            if self.buf[1] == b'[' {
                let mut i = 2;
                while i < self.buf.len() {
                    if (0x40..=0x7e).contains(&self.buf[i]) {
                        let seq = self.buf[2..=i].to_vec();
                        self.buf.drain(..=i);
                        return Some(Ok(map_csi(&seq)));
                    }
                    i += 1;
                }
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
                0x13 => Key::CtrlS,
                0x03 => Key::CtrlC,
                0x01 => Key::CtrlA,
                0x05 => Key::CtrlE,
                0x0b => Key::CtrlK,
                0x0c => Key::CtrlL,
                0x15 => Key::CtrlU,
                0x17 => Key::CtrlW,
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
}

