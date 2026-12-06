//! Low-level JSON scanning primitives shared by both document readers: the
//! streaming `Scan` over a worker record and the materialising `JsonParser`
//! over `settings.json`. They operate on the document bytes plus a
//! caller-owned cursor, so the escape, UTF-8 and literal rules live in exactly
//! one place and the two scanners cannot drift apart. Each caller only layers
//! its own value handling on top (`skip_value` vs `value`).

pub(crate) fn scan_slice(b: &[u8], start: usize, end: usize) -> Result<&str, String> {
    std::str::from_utf8(&b[start..end]).map_err(|_| "invalid UTF-8 in string".to_string())
}

/// Four hex digits of a `\u` escape.
pub(crate) fn scan_hex4(b: &[u8], pos: &mut usize) -> Result<u32, String> {
    let mut code = 0u32;
    for _ in 0..4 {
        let byte = b.get(*pos).copied().ok_or("truncated unicode escape")?;
        *pos += 1;
        let digit = match byte {
            b'0'..=b'9' => (byte - b'0') as u32,
            b'a'..=b'f' => (byte - b'a' + 10) as u32,
            b'A'..=b'F' => (byte - b'A' + 10) as u32,
            _ => return Err("invalid unicode escape".to_string()),
        };
        code = code * 16 + digit;
    }
    Ok(code)
}

/// Match a bare literal (`true`/`false`/`null`) at the cursor, advancing past
/// it on success.
pub(crate) fn scan_literal(b: &[u8], pos: &mut usize, word: &[u8]) -> Result<(), String> {
    if b[*pos..].starts_with(word) {
        *pos += word.len();
        Ok(())
    } else {
        Err(format!(
            "invalid literal, expected `{}`",
            String::from_utf8_lossy(word)
        ))
    }
}

/// Decode a JSON string starting at the cursor into `out`; shared by the kept
/// and skipped paths of both scanners, since the escape rules are the same and
/// skipping still has to validate them.
pub(crate) fn scan_string_into(b: &[u8], pos: &mut usize, out: &mut String) -> Result<(), String> {
    match b.get(*pos).copied() {
        Some(b'"') => *pos += 1,
        Some(found) => {
            return Err(format!(
                "expected `{}` but found `{}` at char {}",
                char::from(b'"'),
                char::from(found),
                *pos
            ))
        }
        None => return Err(format!("expected `{}` but input ended", char::from(b'"'))),
    }
    let mut run = *pos;
    loop {
        match b.get(*pos).copied() {
            None => return Err("unterminated string".to_string()),
            Some(b'"') => {
                out.push_str(scan_slice(b, run, *pos)?);
                *pos += 1;
                return Ok(());
            }
            Some(b'\\') => {
                out.push_str(scan_slice(b, run, *pos)?);
                *pos += 1;
                match b.get(*pos).copied() {
                    Some(b'n') => {
                        out.push('\n');
                        *pos += 1;
                    }
                    Some(b'r') => {
                        out.push('\r');
                        *pos += 1;
                    }
                    Some(b't') => {
                        out.push('\t');
                        *pos += 1;
                    }
                    Some(b'b') => {
                        out.push('\u{8}');
                        *pos += 1;
                    }
                    Some(b'f') => {
                        out.push('\u{c}');
                        *pos += 1;
                    }
                    Some(b'"') => {
                        out.push('"');
                        *pos += 1;
                    }
                    Some(b'\\') => {
                        out.push('\\');
                        *pos += 1;
                    }
                    Some(b'/') => {
                        out.push('/');
                        *pos += 1;
                    }
                    Some(b'u') => {
                        *pos += 1;
                        let code = scan_hex4(b, pos)?;
                        if (0xd800..=0xdbff).contains(&code) {
                            if b.get(*pos).copied() != Some(b'\\') {
                                return Err("unpaired surrogate in string".to_string());
                            }
                            *pos += 1;
                            if b.get(*pos).copied() != Some(b'u') {
                                return Err("unpaired surrogate in string".to_string());
                            }
                            *pos += 1;
                            let low = scan_hex4(b, pos)?;
                            if !(0xdc00..=0xdfff).contains(&low) {
                                return Err("invalid surrogate pair".to_string());
                            }
                            let combined = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                            out.push(char::from_u32(combined).ok_or("invalid unicode codepoint")?);
                        } else {
                            out.push(char::from_u32(code).ok_or("invalid unicode codepoint")?);
                        }
                        // `scan_hex4` consumed the digits; the next byte starts
                        // a fresh raw run.
                        run = *pos;
                        continue;
                    }
                    Some(byte) => return Err(format!("invalid escape `\\{}`", char::from(byte))),
                    None => return Err("unterminated escape".to_string()),
                }
                run = *pos;
            }
            Some(_) => *pos += 1,
        }
    }
}

pub(crate) fn scan_string(b: &[u8], pos: &mut usize) -> Result<String, String> {
    let mut out = String::new();
    scan_string_into(b, pos, &mut out)?;
    Ok(out)
}

/// Scan and validate a JSON number at the cursor, returning its raw text;
/// shared by the kept and skipped paths of both scanners. Floats matter:
/// `settings.json` stores them (compaction thresholds, timeouts), so the
/// fraction and exponent must survive. JSON has no leading zeros: `0` and
/// `0.5` are valid, `01` is not.
pub(crate) fn scan_number<'a>(b: &'a [u8], pos: &mut usize) -> Result<&'a str, String> {
    let start = *pos;
    while matches!(
        b.get(*pos).copied(),
        Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
    ) {
        *pos += 1;
    }
    let raw = scan_slice(b, start, *pos)?;
    let body = raw.strip_prefix('-').unwrap_or(raw);
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let (int_part, frac) = match mantissa.find('.') {
        Some(i) => (&mantissa[..i], Some(&mantissa[i + 1..])),
        None => (mantissa, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let int_ok = digits(int_part) && (int_part == "0" || !int_part.starts_with('0'));
    let exp_ok = match exponent {
        None => true,
        Some(e) => digits(e.strip_prefix(['+', '-']).unwrap_or(e)),
    };
    if int_ok && frac.map(digits).unwrap_or(true) && exp_ok {
        Ok(raw)
    } else {
        Err(format!("invalid number `{}`", raw))
    }
}
