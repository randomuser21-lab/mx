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
    // Standard base64 (padded or unpadded) and nothing else. The loop below
    // used to skip every `=` and every ASCII space, so `Q=Q`, `QQ`, `=` alone
    // and `QR` all "decoded" -- to bytes, or to nothing at all -- and the
    // caller was told its cursor was not JSON instead of being told it was not
    // base64. The padding is validated here, once, so the loop only ever sees
    // alphabet characters.
    let body = text.as_bytes();
    let pad = body.iter().rev().take_while(|b| **b == b'=').count();
    let data = &body[..body.len() - pad];
    let consistent = match pad {
        0 => matches!(data.len() % 4, 0 | 2 | 3),
        1 => data.len() % 4 == 3,
        2 => data.len() % 4 == 2,
        _ => false,
    };
    if !consistent || data.contains(&b'=') || (data.is_empty() && pad > 0) {
        return Err("invalid base64 padding".to_string());
    }
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 2);
    let mut bits: u32 = 0;
    let mut held: u32 = 0;
    for byte in data {
        let value = B64.iter().position(|b| b == byte).ok_or_else(|| {
            // `--since` is caller-supplied, so the offending character is
            // argv text: sanitize before it reaches the terminal.
            format!(
                "invalid base64 character `{}`",
                display_safe(&(*byte as char).to_string(), false)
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
