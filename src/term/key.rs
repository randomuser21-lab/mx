//! Key model and the incremental parser that turns a byte stream (which may
//! split escape sequences, UTF-8 code points or bracketed-paste markers across
//! reads) into [`Key`] events.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Key {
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
    /// Any other control byte: in input mode it is forwarded to the worker
    /// pane as its tmux name `C-x` by `tmux::Tmux::send_key`, so a
    /// session can receive the keys a terminal would send.
    Ctrl(char),
    /// Alt with another key: the terminal sends `ESC` and the key in one
    /// write. It is not `Esc` then the key, which would leave typing mode and
    /// run the key as a command.
    Alt(Box<Key>),
    /// A whole bracketed paste (`ESC[200~` … `ESC[201~`) as one event
    /// (TUI-03). The bytes are data, never commands: routing it by mode
    /// is the key handler's job — inserted into a text field, forwarded
    /// to a typed-into session, or dropped on the browse screen so a
    /// pasted `x`/`q`/`r` cannot fire. Invalid UTF-8 is lossy-decoded, and
    /// line ends are `\n` whatever the terminal sent.
    /// This variant is why `Key` is no longer `Copy`.
    Paste(String),
    Unknown,
}

/// How long a lone `ESC` at the end of a read is held before
/// [`KeyParser::flush_expired`] resolves it as the `Esc` key (TUI-03).
/// A terminal sends a whole escape sequence in one write almost
/// always, so a following read either completes the sequence within
/// milliseconds or the `ESC` really was the key. The dashboard loop
/// asks [`KeyParser::esc_deadline`] how long it may wait and wakes on
/// that deadline, so the held `ESC` resolves at `ESC_TIMEOUT` rather
/// than on the next refresh tick.
pub(crate) const ESC_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Default)]
pub(crate) struct KeyParser {
    buf: Vec<u8>,
    /// Inside a bracketed paste: gather every byte until ESC[201~ and
    /// emit them as one [`Key::Paste`]. Bounded by [`PASTE_MAX`].
    pasting: bool,
    /// Inside a sequence whose bytes are dropped up to its end marker.
    dropping: Option<Dropping>,
    /// When the last bytes arrived, to tell a paste that stopped short.
    last_read: Option<std::time::Instant>,
    /// Bytes of the paste accumulated so far, emitted as one
    /// [`Key::Paste`] at the end marker. Bounded with the in-flight
    /// buffer by [`PASTE_MAX`].
    paste_buf: Vec<u8>,
    /// A bare `ESC O` held over from the previous read, with the same
    /// one-read abandonment as the CSI guard (`held_csi`): a third
    /// byte arriving in the next read completes the SS3 sequence, and
    /// one that maps to nothing degrades to the literal bytes instead
    /// of eating a user key as `Unknown` (TUI-03).
    held_ss3: bool,
    /// A lone `ESC` at the very end of the previous read, held until
    /// the next read completes a split sequence or the shape of the
    /// next byte proves it was the `Esc` key (or
    /// [`KeyParser::flush_expired`] times it out). See [`ESC_TIMEOUT`].
    held_esc: bool,
    /// When the held lone `ESC` arrived, for the timeout.
    esc_since: Option<std::time::Instant>,
    /// A bare `ESC[` held over from the previous read, waiting to see whether
    /// the next read completes a sequence split across reads (`ESC[` then `A`
    /// reassembling into `Up`). One read only: a stray introducer falls back
    /// to parking so it can't swallow the next key.
    held_csi: bool,
}

/// A sequence that is read to its end and thrown away.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dropping {
    /// The rest of a paste that passed [`PASTE_MAX`].
    Paste,
    /// An OSC, DCS or APC string: the terminal answering a query, not a key.
    Reply,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
/// A paste longer than this is dropped whole, up to its end marker.
const PASTE_MAX: usize = 1 << 20;
/// A paste arrives in one go. After this long without its end marker, a lone
/// key press is the user at the keyboard, not more of the paste.
const PASTE_STALL: std::time::Duration = std::time::Duration::from_secs(2);

impl KeyParser {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<Key> {
        self.push_at(bytes, std::time::Instant::now())
    }

    fn push_at(&mut self, bytes: &[u8], now: std::time::Instant) -> Vec<Key> {
        self.resume_on_key_press(bytes, now);
        if !bytes.is_empty() {
            self.last_read = Some(now);
        }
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

    /// A paste or a reply whose end never comes (cut by a suspend/resume) must
    /// not mute the keyboard for good: a read that is exactly one key press
    /// ends it. A paste still being gathered must also have stalled.
    fn resume_on_key_press(&mut self, bytes: &[u8], now: std::time::Instant) {
        let stalled = self.pasting
            && self
                .last_read
                .is_some_and(|at| now.duration_since(at) >= PASTE_STALL);
        if !(stalled || self.dropping.is_some()) || !is_key_press(bytes) {
            return;
        }
        // The buffer holds at most the start of the end marker here.
        let mut tail = self.buf.clone();
        tail.extend_from_slice(bytes);
        let ends = if self.dropping == Some(Dropping::Reply) {
            tail == b"\x1b" || reply_end(&tail).is_some()
        } else {
            PASTE_END.starts_with(&tail) || tail.starts_with(PASTE_END)
        };
        if !ends {
            self.buf.clear();
            self.paste_buf.clear();
            self.pasting = false;
            self.dropping = None;
        }
    }

    /// Resolve a held lone `ESC` whose timeout has elapsed into
    /// [`Key::Esc`]. Loops call this on every tick where the read
    /// produced nothing (the parser cannot wake itself — it only sees
    /// bytes when the loop hands them over). CSI/SS3 introducers are
    /// not flushed here: they carry the one-read abandonment instead,
    /// because an `ESC[` with no following byte ever is not a complete
    /// key the way a bare `ESC` is.
    pub(crate) fn flush_expired(&mut self) -> Vec<Key> {
        self.flush_expired_at(std::time::Instant::now())
    }

    /// How long the loop may wait before it has to call
    /// [`KeyParser::flush_expired`], so a held lone `ESC` resolves at
    /// [`ESC_TIMEOUT`] instead of on the next refresh tick. `None` when
    /// nothing is held.
    pub(crate) fn esc_deadline(&self) -> Option<std::time::Duration> {
        if self.held_esc && self.buf.as_slice() == [0x1b] {
            if let Some(since) = self.esc_since {
                return Some(ESC_TIMEOUT.saturating_sub(since.elapsed()));
            }
        }
        None
    }

    fn flush_expired_at(&mut self, now: std::time::Instant) -> Vec<Key> {
        if self.held_esc && self.buf.as_slice() == [0x1b] {
            if let Some(since) = self.esc_since {
                if now.duration_since(since) >= ESC_TIMEOUT {
                    self.buf.clear();
                    self.held_esc = false;
                    self.esc_since = None;
                    return vec![Key::Esc];
                }
            }
        }
        Vec::new()
    }

    fn next_key(&mut self) -> Option<Result<Key, ()>> {
        if self.buf.is_empty() {
            return None;
        }
        if self.pasting {
            return self.consume_paste();
        }
        if let Some(what) = self.dropping {
            return self.drop_sequence(what);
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
            self.paste_buf.clear();
            self.held_csi = false;
            self.held_ss3 = false;
            self.held_esc = false;
            self.esc_since = None;
            return self.consume_paste();
        }
        let b = self.buf[0];
        if b == 0x1b {
            if self.buf.len() == 1 {
                // A lone ESC at the end of a read (TUI-03): hold it
                // rather than emitting `Esc` at once. The next read
                // either completes a split sequence (`ESC` then `[A`
                // is `Up`), proves the ESC was the key (any other byte
                // degrades to `Esc` + that byte below), or the loop's
                // timeout flush resolves it. Emitting at once made a
                // split arrow read as `Esc`, `[`, `A` — in master that
                // lone ESC was even documented as a quit.
                if !self.held_esc {
                    self.held_esc = true;
                    self.esc_since = self.last_read;
                }
                return None;
            }
            // A second byte arrived: the held ESC resolves by shape.
            // `[`/`O` continue into their branches below. Anything else is
            // an Alt-modified key when it came with the ESC, or right behind
            // it: a slow link splits the pair, and reading it as `Esc` then a
            // command key would run that command. Later than that, it was a
            // bare Esc and then a key: no hand is that fast on two keys.
            let was_held = self.held_esc
                && self
                    .esc_since
                    .zip(self.last_read)
                    .is_none_or(|(esc, now)| now.duration_since(esc) >= ESC_TIMEOUT);
            self.held_esc = false;
            self.esc_since = None;
            if is_reply_start(&self.buf) {
                self.dropping = Some(Dropping::Reply);
                return self.drop_sequence(Dropping::Reply);
            }
            if was_held && self.buf[1] != b'[' && self.buf[1] != b'O' {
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
                        // Nobody types `ESC[?`: a private marker makes it a
                        // terminal's reply, split between two reads.
                        let private = matches!(self.buf[2], b'<'..=b'?');
                        if held && !private && matches!(key, Key::Unknown) {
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
                    // the terminal sent while we were away). Drop what came
                    // before that byte and re-parse from it, so a following
                    // key still reaches the dashboard. It is not an `Esc`:
                    // that would leave typing mode behind the user's back.
                    if !matches!(b, b' '..=b'?') {
                        self.buf.drain(..i);
                        self.held_csi = false;
                        return Some(Ok(Key::Unknown));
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
                    // Hold for one read, like the CSI guard below: a
                    // split `ESC O` + `A` reassembles into `Up`.
                    self.held_ss3 = true;
                    return None;
                }
                let held = self.held_ss3;
                let key = match self.buf[2] {
                    b'A' => Key::Up,
                    b'B' => Key::Down,
                    b'C' => Key::Right,
                    b'D' => Key::Left,
                    b'H' => Key::Home,
                    b'F' => Key::End,
                    _ => Key::Unknown,
                };
                self.held_ss3 = false;
                // A held sequence completing to nothing was a stray
                // introducer, not a key: drop the ESC and re-parse the
                // rest as literal bytes, so the byte that arrived in
                // the next read (`q`) reaches the dashboard instead of
                // being eaten as the sequence's terminator (TUI-03).
                if held && matches!(key, Key::Unknown) {
                    self.buf.remove(0);
                    return self.next_key();
                }
                self.buf.drain(..3);
                return Some(Ok(key));
            }
            self.held_ss3 = false;
            if self.buf[1] == 0x1b {
                self.buf.remove(0);
                // Some terminals send Alt+arrow as `ESC ESC [ A`.
                if matches!(self.buf.get(1), Some(b'[' | b'O')) {
                    return self.next_key();
                }
                return Some(Ok(Key::Esc));
            }
            if self.buf.len() <= utf8_len(self.buf[1]) {
                return None;
            }
            self.buf.remove(0);
            return self
                .next_key()
                .map(|key| key.map(|key| Key::Alt(Box::new(key))));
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
        if let Ok(s) = std::str::from_utf8(&bytes) {
            let ch = s.chars().next().unwrap_or('?');
            self.buf.drain(..len);
            Some(Ok(Key::Char(ch)))
        } else {
            self.buf.remove(0);
            Some(Err(()))
        }
    }

    /// Accumulate pasted bytes until `ESC[201~`, then emit them as one
    /// [`Key::Paste`]. Only a possible partial end marker is kept in
    /// the buffer between reads, so a paste split across reads (marker
    /// included) still terminates correctly. A paste that passes
    /// [`PASTE_MAX`] is dropped whole — nothing is emitted — and so is the
    /// rest of it, which would otherwise be read as commands.
    ///
    /// Many terminals send `CR` for a line end inside a paste. It becomes
    /// `\n` here, on input: the shared sanitizer drops `CR`, so the lines
    /// would run into each other.
    fn consume_paste(&mut self) -> Option<Result<Key, ()>> {
        if let Some(pos) = find_bytes(&self.buf, PASTE_END) {
            self.paste_buf.extend_from_slice(&self.buf[..pos]);
            let content = std::mem::take(&mut self.paste_buf);
            self.buf.drain(..pos + PASTE_END.len());
            self.pasting = false;
            if content.is_empty() {
                return Some(Err(()));
            }
            let text = String::from_utf8_lossy(&content);
            return Some(Ok(Key::Paste(
                text.replace("\r\n", "\n").replace('\r', "\n"),
            )));
        }
        let take = self.buf.len() - partial_paste_end(&self.buf);
        if self.paste_buf.len() + take >= PASTE_MAX {
            self.paste_buf = Vec::new();
            self.pasting = false;
            self.dropping = Some(Dropping::Paste);
            return self.drop_sequence(Dropping::Paste);
        }
        self.paste_buf.extend_from_slice(&self.buf[..take]);
        self.buf.drain(..take);
        None
    }

    /// Throw bytes away up to the end marker of `what`, keeping only a
    /// possible partial marker between reads.
    fn drop_sequence(&mut self, what: Dropping) -> Option<Result<Key, ()>> {
        let (end, partial) = match what {
            Dropping::Paste => (
                find_bytes(&self.buf, PASTE_END).map(|at| at + PASTE_END.len()),
                partial_paste_end(&self.buf),
            ),
            Dropping::Reply => (
                reply_end(&self.buf),
                usize::from(self.buf.ends_with(b"\x1b")),
            ),
        };
        if let Some(end) = end {
            self.buf.drain(..end);
            self.dropping = None;
            return Some(Err(()));
        }
        self.buf.drain(..self.buf.len() - partial);
        None
    }
}

/// How many bytes at the end of `buf` may be the start of [`PASTE_END`].
fn partial_paste_end(buf: &[u8]) -> usize {
    (1..PASTE_END.len())
        .rev()
        .find(|n| buf.ends_with(&PASTE_END[..*n]))
        .unwrap_or(0)
}

/// Whether `buf` opens a string a terminal answers a query with: OSC with its
/// number, DCS with its parameters, or a kitty graphics APC. The third byte is
/// what tells it from Alt+`]`, Alt+`P` and Alt+`_`.
fn is_reply_start(buf: &[u8]) -> bool {
    matches!(
        buf,
        [0x1b, b']', b'0'..=b'9', ..]
            | [0x1b, b'P', b'0'..=b'9' | b'>' | b'!' | b'$' | b'+', ..]
            | [0x1b, b'_', b'G', ..]
    )
}

/// Where a reply string ends in `buf`, past its BEL or ST (`ESC \`).
fn reply_end(buf: &[u8]) -> Option<usize> {
    let bel = buf.iter().position(|b| *b == 0x07).map(|at| at + 1);
    let st = find_bytes(buf, b"\x1b\\").map(|at| at + 2);
    match (bel, st) {
        (Some(bel), Some(st)) => Some(bel.min(st)),
        (bel, st) => bel.or(st),
    }
}

/// Whether one read is exactly one key press: a single character, or one short
/// escape sequence.
fn is_key_press(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|s| s.chars().count() == 1)
        || (bytes.len() <= 8 && bytes.starts_with(b"\x1b") && !bytes[1..].contains(&0x1b))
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
            let num: String = s.chars().filter(char::is_ascii_digit).collect();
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
    fn bracketed_paste_is_one_event_as_a_whole() {
        // TUI-03: the paste is emitted whole, as data. Routing (insert,
        // forward, or drop on the browse screen) is the caller's job —
        // what matters here is that its bytes never surface as keys.
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b[200~").is_empty());
        assert!(p.push(b"delete xXr q\nsecond line").is_empty());
        assert_eq!(
            p.push(b"\x1b[201~"),
            vec![Key::Paste("delete xXr q\nsecond line".to_string())]
        );
        // Normal keys after the paste still work.
        assert_eq!(p.push(b"j"), vec![Key::Char('j')]);
    }

    #[test]
    fn bracketed_paste_markers_split_between_reads() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b[20").is_empty());
        assert!(p.push(b"0~rest\x1b[2").is_empty());
        // The content before the split end marker survives intact.
        assert_eq!(p.push(b"01~"), vec![Key::Paste("rest".to_string())]);
        assert_eq!(p.push(b"k"), vec![Key::Char('k')]);
    }

    #[test]
    fn paste_bytes_do_not_become_commands() {
        let mut p = KeyParser::default();
        let keys = p.push(b"\x1b[200~x X r d q\x1b[201~");
        assert_eq!(keys, vec![Key::Paste("x X r d q".to_string())]);
        // An empty paste emits nothing at all.
        assert!(p.push(b"\x1b[200~\x1b[201~").is_empty());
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

    #[test]
    fn an_unfinished_paste_ends_on_a_key_press_after_a_stall() {
        let mut p = KeyParser::default();
        let start = std::time::Instant::now();
        assert!(p.push_at(b"\x1b[200~cut", start).is_empty());
        // One more byte of a slow paste is still the paste.
        assert!(p.push_at(b"q", start + PASTE_STALL / 2).is_empty());
        let later = start + PASTE_STALL * 2;
        // A long read after a stall is a paste that resumed.
        assert!(p.push_at(b" x r d", later).is_empty());
        let later = later + PASTE_STALL;
        assert_eq!(p.push_at(b"q", later), vec![Key::Char('q')]);
        // An end marker that comes late still ends the paste.
        assert!(p.push_at(b"\x1b[200~ab\x1b[20", later).is_empty());
        assert_eq!(
            p.push_at(b"1~", later + PASTE_STALL),
            vec![Key::Paste("ab".to_string())]
        );
    }

    #[test]
    fn the_rest_of_an_oversized_paste_is_not_read_as_keys() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b[200~").is_empty());
        assert!(p.push(&vec![b'x'; PASTE_MAX]).is_empty());
        assert!(p.push(b"d q X y").is_empty(), "the overflow became keys");
        assert!(p.push(b"tail\x1b[2").is_empty());
        assert_eq!(p.push(b"01~j"), vec![Key::Char('j')]);
    }

    #[test]
    fn a_paste_keeps_its_line_ends() {
        let mut p = KeyParser::default();
        assert_eq!(
            p.push(b"\x1b[200~a\rb\r\nc\nd\x1b[201~"),
            vec![Key::Paste("a\nb\nc\nd".to_string())]
        );
    }

    #[test]
    fn alt_and_a_key_in_one_read_are_one_key() {
        let alt = |key| Key::Alt(Box::new(key));
        let mut p = KeyParser::default();
        assert_eq!(p.push(b"\x1bd"), vec![alt(Key::Char('d'))]);
        assert_eq!(p.push(b"\x1b\r"), vec![alt(Key::Enter)]);
        assert_eq!(
            p.push(b"\x1b\x7fq"),
            vec![alt(Key::Backspace), Key::Char('q')]
        );
        // A character split between two reads stays with its Alt.
        assert!(p.push(b"\x1b\xc3").is_empty());
        assert_eq!(p.push(b"\xa9"), vec![alt(Key::Char('é'))]);
        assert_eq!(p.push(b"\x1b\x1b[A"), vec![Key::Up]);
        assert_eq!(p.push(b"\x1b]"), vec![alt(Key::Char(']'))]);
    }

    #[test]
    fn terminal_replies_are_not_keys() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b]11;rgb:1d1d/dddd/xxxx\x07").is_empty());
        assert_eq!(p.push(b"\x1bP>|XTerm(379)\x1b\\j"), vec![Key::Char('j')]);
        // Split anywhere, the ESC and the terminator included.
        assert!(p.push(b"\x1b").is_empty());
        assert!(p.push(b"]10;rgb:dd").is_empty());
        assert!(p.push(b"dd/qq\x1b").is_empty());
        assert!(p.push(b"\\").is_empty());
        // A mode report carries an intermediate byte; a DA reply may be split.
        assert_eq!(p.push(b"\x1b[?2026;2$y"), vec![Key::Unknown]);
        assert!(p.push(b"\x1b[?6").is_empty());
        assert_eq!(p.push(b"2;1c"), vec![Key::Unknown]);
        // One whose end never comes gives way to the next key press.
        assert!(p.push(b"\x1b]11;rgb:").is_empty());
        assert_eq!(p.push(b"q"), vec![Key::Char('q')]);
    }

    #[test]
    fn a_ss3_split_across_reads_reassembles() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1bO").is_empty());
        assert_eq!(p.push(b"A"), vec![Key::Up]);
        // In one read it still parses as before.
        assert_eq!(p.push(b"\x1bOH"), vec![Key::Home]);
    }

    #[test]
    fn a_stray_ss3_introducer_does_not_swallow_the_next_key() {
        // TUI-03, the SS3 twin of the CSI freeze: `ESC O` held from one
        // read met the user's `q` in the next, and the old parser ate
        // `q` as an unmapped SS3 terminator. One-read abandonment
        // degrades it to the literal bytes instead.
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1bO").is_empty());
        assert_eq!(p.push(b"q"), vec![Key::Char('O'), Key::Char('q')]);
        // The same unknown SS3 in a *single* read keeps the old
        // behaviour (one `Unknown`), exactly like a fresh CSI.
        assert_eq!(p.push(b"\x1bOq"), vec![Key::Unknown]);
        assert_eq!(p.push(b"q"), vec![Key::Char('q')]);
    }

    #[test]
    fn a_lone_esc_at_the_end_of_a_read_is_held_not_emitted() {
        // TUI-03: `ESC` ending a read may be the first byte of a
        // sequence whose rest is in the next read.
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b").is_empty());
        assert_eq!(p.push(b"[A"), vec![Key::Up]);
        assert!(p.push(b"\x1b").is_empty());
        assert_eq!(p.push(b"OA"), vec![Key::Up]);
        // An ordinary byte right behind it is an Alt key split in two; a
        // later one proves the ESC was the key.
        let now = std::time::Instant::now();
        assert!(p.push_at(b"\x1b", now).is_empty());
        let alt = Key::Alt(Box::new(Key::Char('q')));
        assert_eq!(p.push_at(b"q", now + ESC_TIMEOUT / 2), vec![alt]);
        assert!(p.push_at(b"\x1b", now).is_empty());
        assert_eq!(
            p.push_at(b"q", now + ESC_TIMEOUT),
            vec![Key::Esc, Key::Char('q')]
        );
    }

    #[test]
    fn a_held_lone_esc_times_out_into_esc() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b").is_empty());
        let since = p.esc_since.expect("held ESC carries a timestamp");
        // Before the timeout the loop's tick must not flush it.
        assert!(p.flush_expired_at(since).is_empty());
        assert_eq!(
            p.flush_expired_at(since + ESC_TIMEOUT),
            vec![Key::Esc],
            "at the timeout the held ESC resolves as Key::Esc"
        );
        // And it resolves once only.
        assert!(p.flush_expired_at(since + ESC_TIMEOUT * 4).is_empty());
        // After the flush, a following `[A` is literal, not a sequence:
        // that is the escape-time tradeoff, documented on ESC_TIMEOUT.
        assert_eq!(p.push(b"[A"), vec![Key::Char('['), Key::Char('A')]);
    }

    #[test]
    fn esc_deadline_tracks_a_held_lone_esc() {
        let mut p = KeyParser::default();
        // Nothing held: no deadline to wake for.
        assert_eq!(p.esc_deadline(), None);
        assert!(p.push(b"\x1b").is_empty());
        let d = p
            .esc_deadline()
            .expect("a held lone ESC carries a deadline");
        assert!(d <= ESC_TIMEOUT, "{d:?} must not exceed the timeout");
        // Once flush_expired_at resolves it, the deadline is gone.
        let since = p.esc_since.expect("held ESC carries a timestamp");
        assert_eq!(p.flush_expired_at(since + ESC_TIMEOUT), vec![Key::Esc]);
        assert_eq!(p.esc_deadline(), None, "resolved ESC holds no deadline");
        // An ordinary key leaves nothing held either.
        assert_eq!(p.push(b"q"), vec![Key::Char('q')]);
        assert_eq!(p.esc_deadline(), None);
    }

    #[test]
    fn esc_deadline_ignores_a_held_csi_introducer() {
        // `ESC[` is not a lone `ESC` key: it carries the one-read
        // abandonment, not the timeout flush.
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b[").is_empty());
        assert_eq!(p.esc_deadline(), None);
    }

    #[test]
    fn a_second_lone_esc_resolves_the_first() {
        let mut p = KeyParser::default();
        assert!(p.push(b"\x1b").is_empty());
        // The next byte is another ESC: the first resolves as Esc, the
        // second is now the held one.
        assert_eq!(p.push(b"\x1b"), vec![Key::Esc]);
        let since = p.esc_since.expect("second ESC held afresh");
        assert_eq!(p.flush_expired_at(since + ESC_TIMEOUT), vec![Key::Esc]);
    }
}
