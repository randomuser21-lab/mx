use super::parse::parse_manifest;
use crate::util::display_safe;
use std::path::PathBuf;

pub(super) fn parse_string(value: &str) -> Result<String, String> {
    let v = value.trim();
    if v.is_empty() {
        return Ok(String::new());
    }
    unquote(v)
}

pub(crate) fn unquote(v: &str) -> Result<String, String> {
    let v = v.trim();
    let quote = match v.chars().next() {
        Some(c @ ('"' | '\'')) => c,
        _ => return Ok(v.to_string()),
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
    let close = close.ok_or_else(|| {
        format!("unterminated string (missing closing {})", quote)
    })?;
    if !v[close + 1..].trim().is_empty() {
        return Err("unexpected text after closing quote".to_string());
    }
    let inner = &v[1..close];
    if quote == '"' {
        unescape(inner)
    } else {
        Ok(inner.to_string())
    }
}

fn unescape(s: &str) -> Result<String, String> {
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
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    Ok(out)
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

/// Parse a plugin manifest: a flat TOML document whose root keys describe the
/// plugin, `kind` required. Everything else is left to `plugin::validate`.
pub(crate) fn parse_plugin(content: &str) -> Result<crate::plugin::Plugin, String> {
    let layer = parse_manifest(content)?.plugin;
    let kind = match layer.kind {
        Some(k) => crate::plugin::Kind::parse(&k).ok_or_else(|| {
            format!("unknown kind `{}` (known: cli, panel, tool, harness, hook)", k)
        })?,
        None => {
            return Err("plugin has no kind (known: cli, panel, tool, harness, hook)".to_string())
        }
    };
    Ok(crate::plugin::Plugin {
        name: layer.name.unwrap_or_default(),
        kind,
        description: layer.description.unwrap_or_default(),
        command: layer.command.unwrap_or_default(),
        requires: layer.requires.unwrap_or_default(),
        enabled: layer.enabled.unwrap_or(true),
        mcp: layer.mcp,
        schema_version: layer
            .schema_version
            .unwrap_or(crate::plugin::SCHEMA_VERSION),
        engines: layer.engines,
        interval: layer.interval.unwrap_or(1),
        hooks: crate::plugin::Hooks {
            status: layer.hooks.status,
            install: layer.hooks.install,
            doctor: layer.hooks.doctor,
            spawn: layer.hooks.spawn,
            mcp: layer.hooks.mcp,
        },
        path: PathBuf::new(),
        // Placeholder: `plugin::parse_file` overwrites both `path` and `origin`
        // with the real values before the plugin is validated or loaded.
        origin: crate::plugin::Origin::Project,
    })
}