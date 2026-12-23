//! TOML string quoting shared by the config writer and the harness specs.

/// Quote and escape one value for a TOML basic string.
pub(crate) fn toml_string(s: &str) -> String {
    use std::fmt::Write as _;
    // Escape `\`, `"`, and every control character. TOML forbids raw control
    // chars (U+0000–U+001F, U+007F) in basic strings, and a raw newline would
    // terminate the value and inject arbitrary keys. `\b`, `\t`, `\n`, `\f`,
    // `\r` have short escapes; the rest use `\uXXXX`.
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
