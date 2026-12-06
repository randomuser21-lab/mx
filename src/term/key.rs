//! Key model and the incremental parser that turns a byte stream (which may
//! split escape sequences, UTF-8 code points or bracketed-paste markers across
//! reads) into [`Key`] events.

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
                // A sequence held over from the previous read: keep the guard
                // until it completes or is abandoned. Clearing it on a
                // parameter byte let a later user key become the "final byte"
                // and be silently eaten.
                let held = self.held_csi;
                if held && self.buf.len() == 2 {
                    // No new byte yet: keep holding for one more read.
                    return None;
                }
                // Parameter and intermediate bytes (0x20..=0x3f) may repeat;
                // the first byte in 0x40..=0x7e is the final byte.
                let mut i = 2;
                while i < self.buf.len() {
                    let b = self.buf[i];
                    if (0x40..=0x7e).contains(&b) {
                        let key = map_csi(&self.buf[2..=i]);
                        // A held sequence that completes to an unmapped key
                        // was a stray introducer, not a key: drop the ESC so
                        // the bytes — including a user's `q` — reach the
                        // dashboard instead of being consumed as Unknown.
                        if held && matches!(key, Key::Unknown) {
                            self.buf.remove(0);
                            self.held_csi = false;
                            return self.next_key();
                        }
                        self.buf.drain(..=i);
                        self.held_csi = false;
                        return Some(Ok(key));
                    }
                    // A byte that cannot continue a CSI sequence means the
                    // introducer was stray (a mouse report's tail, an escape
                    // the terminal sent while we were away). Drop the ESC and
                    // re-parse from the next byte, so a following `q` still
                    // reaches the dashboard.
                    if !matches!(b, b'0'..=b'?') {
                        self.buf.remove(0);
                        self.held_csi = false;
                        return Some(Ok(Key::Esc));
                    }
                    i += 1;
                }
                // No final byte yet: hold for one read so a sequence split
                // across reads reassembles. Any later byte that completes it
                // to something unmapped is re-parsed above, so a stray
                // introducer can never swallow the next keystroke.
                self.held_csi = true;
                // A CSI with no final byte is capped at 32 bytes: a malformed
                // stream cannot grow the buffer without bound.
                if self.buf.len() > 32 {
                    self.buf.clear();
                    self.held_csi = false;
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
    fn a_split_csi_with_parameters_does_not_eat_the_next_key() {
        let mut p = KeyParser::default();
        // A terminal's `ESC[` arrives alone, then a parameter byte. The old
        // guard was cleared on that byte, so the user's `q` was taken as the
        // sequence's final byte and silently dropped: one dead keystroke.
        assert!(p.push(b"\x1b[").is_empty());
        assert!(p.push(b"2").is_empty());
        assert_eq!(
            p.push(b"q"),
            vec![Key::Char('['), Key::Char('2'), Key::Char('q')]
        );
        // A genuine split sequence still reassembles after parameters.
        assert!(p.push(b"\x1b[").is_empty());
        assert!(p.push(b"3").is_empty());
        assert_eq!(p.push(b"~"), vec![Key::Delete]);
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
}
