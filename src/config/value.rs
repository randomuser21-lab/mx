use crate::util::display_safe;

pub(super) fn parse_string(value: &str) -> Result<String, String> {
    let v = value.trim();
    if v.is_empty() {
        return Ok(String::new());
    }
    if v.starts_with('[') {
        return Err(format!(
            "expected a string, got the array `{}`",
            display_safe(v, false)
        ));
    }
    unquote(v)
}

pub(crate) fn unquote(v: &str) -> Result<String, String> {
    let v = v.trim();
    let Some(quote @ ('"' | '\'')) = v.chars().next() else {
        return Ok(v.to_string());
    };
    // Walk to the real closing quote, honoring `\"` escapes in basic (double)
    // strings; literal (single) strings have no escapes. Anything non-blank
    // after the close is a config mistake, not part of the value.
    let bytes = v.as_bytes();
    let mut escaped = false;
    let mut close = None;
    for (i, &c) in bytes.iter().enumerate().skip(1) {
        if quote == '"' && escaped {
            escaped = false;
            continue;
        }
        if quote == '"' && c == b'\\' {
            escaped = true;
            continue;
        }
        if c == quote as u8 {
            close = Some(i);
            break;
        }
    }
    let close = close.ok_or_else(|| format!("unterminated string (missing closing {quote})"))?;
    if !v[close + 1..].trim().is_empty() {
        return Err("unexpected text after closing quote".to_string());
    }
    let inner = &v[1..close];
    if quote == '"' {
        Ok(unescape(inner))
    } else {
        Ok(inner.to_string())
    }
}

/// Expand the `\n`-style escapes of a double-quoted TOML literal string.
/// Literal (single-quoted) strings never reach here. Unrecognized escapes
/// keep the backslash, and a trailing backslash is kept too: neither can
/// fail, so this returns `String`.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            // `\"` and `\\` push the escaped character itself.
            Some(escaped @ ('"' | '\\')) => out.push(escaped),
            // `toml_string` writes every other control character as `\uXXXX`;
            // without this arm a config `mx init` wrote read back with a
            // literal backslash-u sequence. TOML also has the eight-digit
            // `\UXXXXXXXX`. Anything that is not exactly that many hex digits
            // stays literal.
            Some(kind @ ('u' | 'U')) => {
                let len = if kind == 'u' { 4 } else { 8 };
                let digits: String = chars.by_ref().take(len).collect();
                if let Some(c) = u32::from_str_radix(&digits, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .filter(|_| digits.len() == len)
                {
                    out.push(c);
                } else {
                    out.push('\\');
                    out.push(kind);
                    out.push_str(&digits);
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

pub(super) fn parse_bool(value: &str) -> Result<bool, String> {
    match value.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "expected true or false, got `{}`",
            display_safe(other, false)
        )),
    }
}

pub(super) fn parse_array(value: &str) -> Result<Vec<String>, String> {
    let v = value.trim();
    if !v.starts_with('[') || !v.ends_with(']') {
        return Err(format!(
            "expected a string array, got `{}`",
            display_safe(v, false)
        ));
    }
    let inner = &v[1..v.len() - 1];
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        // Only double-quoted strings honor a backslash escape; single-quoted
        // (literal) strings do not, matching split_line and unquote.
        if ch == '\\' && quote == Some('"') {
            current.push(ch);
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            current.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            current.push(ch);
            continue;
        }
        if ch == ',' {
            let item = current.trim();
            if !item.is_empty() {
                items.push(parse_string(item)?);
            }
            current.clear();
            continue;
        }
        current.push(ch);
    }
    if quote.is_some() {
        return Err("unterminated string in array".to_string());
    }
    let item = current.trim();
    if !item.is_empty() {
        items.push(parse_string(item)?);
    }
    Ok(items)
}
