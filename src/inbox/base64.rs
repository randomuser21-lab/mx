//! Minimal base64 for the opaque `--since` / `--json` cursor value.
//!
//! A tiny standard-alphabet codec so the cursor costs no dependency: `encode`
//! is what `Cursor::encode` writes, `decode` is what `Cursor::decode` reads.

use crate::util::display_safe;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(super) fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub(super) fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut bits: u32 = 0;
    let mut held: u32 = 0;
    for ch in text.chars() {
        if ch == '=' || ch.is_ascii_whitespace() {
            continue;
        }
        let value = B64.iter().position(|b| *b as char == ch).ok_or_else(|| {
            // `--since` is caller-supplied, so the offending character is
            // argv text: sanitize before it reaches the terminal.
            format!(
                "invalid base64 character `{}`",
                display_safe(&ch.to_string(), false)
            )
        })? as u32;
        bits = ((bits << 6) | value) & 0xff_ffff;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    Ok(out)
}
