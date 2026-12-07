use std::fmt::Write as _;
use super::scan::{scan_literal, scan_number, scan_string};

pub(crate) fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    json_string_into(&mut out, s);
    out
}

/// Append the JSON string literal for `s` to `out` without allocating.
pub(crate) fn json_string_into(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Shared lightweight JSON value, used by the state files and the MCP server.
#[derive(Debug, Clone)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    /// The literal as written. Kept raw so floats, exponents and large
    /// integers survive a read-modify-write of a file mx does not own.
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn parse(text: &str) -> Result<Json, String> {
        let mut parser = JsonParser {
            text: text.as_bytes(),
            pos: 0,
            depth: 0,
        };
        let value = parser.value()?;
        parser.skip_ws();
        if parser.pos != parser.text.len() {
            return Err(format!("unexpected trailing input at char {}", parser.pos));
        }
        Ok(value)
    }

    pub(crate) fn as_object(&self) -> Option<&Vec<(String, Json)>> {
        match self {
            Json::Object(items) => Some(items),
            _ => None,
        }
    }

    /// Mutable view for read-modify-write of files mx shares with a harness,
    /// such as `.pi/mcp.json`.
    pub(crate) fn as_object_mut(&mut self) -> Option<&mut Vec<(String, Json)>> {
        match self {
            Json::Object(items) => Some(items),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }

    /// String array helper, used by MCP tool arguments.
    pub(crate) fn as_array_strings(&self) -> Option<Vec<String>> {
        match self {
            Json::Array(items) => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => None,
        }
    }

    pub(crate) fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Number(n) => n.parse().ok(),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Serialize a value as compact JSON. Used to rewrite settings files that
    /// mx only partially owns, so untouched keys keep their exact meaning.
    pub(crate) fn to_json(&self) -> String {
        let mut out = String::new();
        self.write_into(&mut out);
        out
    }

    /// Append the compact JSON form of `self` to `out` without allocating a
    /// throwaway `String` per value. `to_json` is the owned wrapper around this.
    pub(crate) fn write_into(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Number(n) => out.push_str(n),
            Json::String(s) => json_string_into(out, s),
            Json::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_into(out);
                }
                out.push(']');
            }
            Json::Object(items) => {
                out.push('{');
                for (i, (k, v)) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    json_string_into(out, k);
                    out.push(':');
                    v.write_into(out);
                }
                out.push('}');
            }
        }
    }

    /// Readable rendering, used when mx edits a configuration file it shares
    /// with the user (Prime Agent's settings keep their shape this way).
    pub(crate) fn to_json_pretty(&self) -> String {
        let mut out = String::new();
        write_pretty(self, 0, &mut out);
        out
    }
}

fn write_pretty(value: &Json, indent: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match value {
        Json::Object(items) if !items.is_empty() => {
            out.push_str("{\n");
            for (i, (key, item)) in items.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                out.push_str(&json_string(key));
                out.push_str(": ");
                write_pretty(item, indent + 1, out);
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(indent));
            out.push('}');
        }
        Json::Array(items) if !items.is_empty() => {
            let flat = items
                .iter()
                .all(|v| !matches!(v, Json::Object(_) | Json::Array(_)));
            if flat {
                out.push('[');
                out.push_str(
                    &items
                        .iter()
                        .map(Json::to_json)
                        .collect::<Vec<_>>()
                        .join(", "),
                );
                out.push(']');
            } else {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    out.push_str(&pad(indent + 1));
                    write_pretty(item, indent + 1, out);
                    if i + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&pad(indent));
                out.push(']');
            }
        }
        other => out.push_str(&other.to_json()),
    }
}

struct JsonParser<'a> {
    /// The document bytes. Walking bytes instead of a `Vec<char>` avoids a
    /// 4x copy of every record: a record is read, parsed and dropped on each
    /// dashboard refresh, so the copy was pure waste. Multi-byte characters
    /// only appear inside string bodies, where the runs between escapes are
    /// copied as a slice, so the byte walk stays valid UTF-8.
    text: &'a [u8],
    pos: usize,
    /// Guards against stack overflow on hostile or corrupt input: a single
    /// deeply nested file must never abort the whole CLI.
    depth: usize,
}

impl JsonParser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn expect(&mut self, expected: char) -> Result<(), String> {
        match self.next() {
            Some(byte) if byte == expected as u8 => Ok(()),
            Some(byte) => Err(format!(
                "expected `{}` but found `{}` at char {}",
                expected,
                char::from(byte),
                self.pos - 1
            )),
            None => Err(format!("expected `{expected}` but input ended")),
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        if self.depth > 64 {
            return Err("JSON nesting too deep".to_string());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Json::String),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(byte) if byte == b'-' || byte.is_ascii_digit() => self.number(),
            Some(byte) => Err(format!(
                "unexpected `{}` at char {}",
                char::from(byte),
                self.pos
            )),
            None => Err("unexpected end of input".to_string()),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        scan_literal(self.text, &mut self.pos, word.as_bytes())
    }

    fn number(&mut self) -> Result<Json, String> {
        // The scanned window is ASCII by construction, so `scan_number`'s
        // UTF-8 step cannot fail on valid input.
        let raw = scan_number(self.text, &mut self.pos)?;
        Ok(Json::Number(raw.to_string()))
    }

    fn string(&mut self) -> Result<String, String> {
        scan_string(self.text, &mut self.pos)
    }

    fn array(&mut self) -> Result<Json, String> {
        self.depth += 1;
        let result = self.array_inner();
        self.depth -= 1;
        result
    }

    fn array_inner(&mut self) -> Result<Json, String> {
        self.expect('[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(Vec::new()));
        }
        let mut items = Vec::new();
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.next() {
                Some(b',') => {}
                Some(b']') => return Ok(Json::Array(items)),
                _ => return Err("expected `,` or `]` in array".to_string()),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.depth += 1;
        let result = self.object_inner();
        self.depth -= 1;
        result
    }

    fn object_inner(&mut self) -> Result<Json, String> {
        self.expect('{')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(items));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(':')?;
            let value = self.value()?;
            items.push((key, value));
            self.skip_ws();
            match self.next() {
                Some(b',') => {}
                Some(b'}') => return Ok(Json::Object(items)),
                _ => return Err("expected `,` or `}` in object".to_string()),
            }
        }
    }
}
