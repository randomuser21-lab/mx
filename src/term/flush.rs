//! Stray-byte handling for the tty buffer: stripping DEC private mode toggles
//! so echoing pending input back cannot reactivate a mouse or paste mode.

/// Upper bound on what [`crate::term::Terminal::flush_pending`] will copy out
/// of the tty.
pub(super) const FLUSH_PENDING_MAX: usize = 8 * 1024;

/// Drop DEC private mode set/reset sequences (`ESC[?...h` / `ESC[?...l`) from
/// `bytes`, so echoing pending input back to the tty cannot reactivate a mouse
/// or paste mode the dashboard disabled. Every other byte — mouse reports
/// (final byte `M`/`m`), ordinary keys, incomplete sequences — passes through
/// unchanged.
pub(super) fn strip_private_modes(bytes: &[u8]) -> Vec<u8> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}