use super::value::{parse_array, parse_bool, parse_string, unquote};
use super::{HarnessLayer, Layer};
use crate::util::display_safe;
use std::fs;
use std::path::Path;

pub(super) fn parse_file(path: &Path) -> Result<Layer, String> {
    let content = fs::read_to_string(path).map_err(|e| {
        format!(
            "cannot read {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    parse(&content).map_err(|e| {
        format!(
            "{}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}

pub(super) fn parse(content: &str) -> Result<Layer, String> {
    parse_inner(content, false)
}

/// Parse a plugin manifest, whose root keys describe the plugin. A
/// `config.toml` goes through [`parse`], which rejects root keys instead of
/// silently swallowing them into the plugin layer.
pub(super) fn parse_manifest(content: &str) -> Result<Layer, String> {
    parse_inner(content, true)
}

fn parse_inner(content: &str, allow_root_keys: bool) -> Result<Layer, String> {
    let mut layer = Layer::default();
    let mut section = Section::Root;
    let mut pending: Option<(usize, String)> = None;
    for (idx, raw) in content.lines().enumerate() {
        let line_no = idx + 1;
        // One pass over the line: strip a trailing comment and find the first
        // unquoted `=` while borrowing, so the common case allocates nothing.
        let (line, assignment) = split_line(raw);
        if line.is_empty() {
            continue;
        }
        if let Some((start_line, mut joined)) = pending.take() {
            joined.push(' ');
            joined.push_str(line);
            if bracket_depth(&joined) > 0 {
                pending = Some((start_line, joined));
            } else {
                let (_, assignment) = split_line(&joined);
                let (key, value) = assignment
                    .ok_or_else(|| format!("line {}: expected key = value", start_line))?;
                apply_value(&mut layer, &section, key, value, start_line, allow_root_keys)?;
            }
            continue;
        }
        if line.starts_with('[') {
            // The header ends at the first `]` outside a quoted name; text after
            // it is ignored, so `[general] junk` is a valid section header.
            let end = section_end(line)
                .ok_or_else(|| format!("line {}: unterminated section", line_no))?;
            let inner = line[1..end].trim();
            if inner == "general" {
                section = Section::General;
            } else if let Some(name) = inner.strip_prefix("harnesses.") {
                let name = unquote(name.trim()).map_err(|e| format!("line {}: {}", line_no, e))?;
                if name.is_empty() {
                    return Err(format!("line {}: empty harness name", line_no));
                }
                if !layer.harnesses.iter().any(|h| h.name == name) {
                    layer.harnesses.push(HarnessLayer {
                        name: name.clone(),
                        ..HarnessLayer::default()
                    });
                }
                section = Section::Harness(name);
            } else if let Some(kind) = inner.strip_prefix("hooks.") {
                let kind = unquote(kind.trim()).map_err(|e| format!("line {}: {}", line_no, e))?;
                if crate::plugin::Hooks::ALL.contains(&kind.as_str()) {
                    section = Section::Hook(kind);
                } else {
                    return Err(format!(
                        "line {}: unknown hook `{}` (known: {})",
                        line_no,
                        display_safe(&kind, false),
                        crate::plugin::Hooks::ALL.join(", ")
                    ));
                }
            } else {
                return Err(format!(
                    "line {}: unknown section [{}] (expected [general], [harnesses.NAME] or [hooks.NAME])",
                    line_no,
                    display_safe(inner, false)
                ));
            }
            continue;
        }
        let (key, value) = assignment
            .ok_or_else(|| format!("line {}: expected key = value", line_no))?;
        if value.trim_start().starts_with('[') && bracket_depth(value) > 0 {
            // The only allocation left on this path: a multi-line array joins
            // its lines into one buffer until the brackets balance.
            pending = Some((line_no, line.to_string()));
            continue;
        }
        apply_value(&mut layer, &section, key, value, line_no, allow_root_keys)?;
    }
    if let Some((line_no, _)) = pending {
        return Err(format!("line {}: unterminated array", line_no));
    }
    Ok(layer)
}

/// Byte index of the `]` that closes a `[section]` header, ignoring a `]` that
/// sits inside a quoted name. Text after the closing bracket is not part of the
/// header.
fn section_end(line: &str) -> Option<usize> {
    let mut quoted = false;
    for (idx, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ']' if !quoted => return Some(idx),
            _ => {}
        }
    }
    None
}

/// Parse `value` as a number, tagging any error with its line and `what`.
/// Each numeric key is one `field = Some(number(value, line_no, "...")?)`.
fn number<T: std::str::FromStr>(value: &str, line_no: usize, what: &str) -> Result<T, String> {
    value
        .trim()
        .parse::<T>()
        .map_err(|_| format!("line {}: {}", line_no, what))
}

fn apply_value(
    layer: &mut Layer,
    section: &Section,
    raw_key: &str,
    value: &str,
    line_no: usize,
    allow_root_keys: bool,
) -> Result<(), String> {
    let key = unquote(raw_key.trim()).map_err(|e| format!("line {}: {}", line_no, e))?;
    // Each helper parses `value` and tags any error with its line, so the match
    // arms below read as `field = Some(kind(value)?)` without repeating the
    // `map_err` boilerplate.
    let string = |v: &str| parse_string(v).map_err(|e| format!("line {}: {}", line_no, e));
    let boolean = |v: &str| parse_bool(v).map_err(|e| format!("line {}: {}", line_no, e));
    let array = |v: &str| parse_array(v).map_err(|e| format!("line {}: {}", line_no, e));
    let column = |v: &str| {
        v.trim().parse::<usize>().map_err(|e| {
            format!(
                "line {}: models_column and models_skip_lines must be non-negative whole numbers (models_column is 1-based, 0 = off): {}",
                line_no, e
            )
        })
    };
    match section {
        Section::General => {
            let g = &mut layer.general;
            match key.as_str() {
                "default_harness" => g.default_harness = Some(string(value)?),
                "return_key" => g.return_key = Some(string(value)?),
                "status_hint" => g.status_hint = Some(boolean(value)?),
                "session_prefix" => g.session_prefix = Some(string(value)?),
                "orchestrator_session" => g.orchestrator_session = Some(string(value)?),
                "socket" => g.socket = Some(string(value)?),
                "brief" => g.brief = Some(boolean(value)?),
                "brief_extra" => g.brief_extra = Some(string(value)?),
                "max_depth" => {
                    g.max_depth = Some(number(value, line_no, "max_depth must be a number")?)
                }
                "restore_on_start" => g.restore_on_start = Some(boolean(value)?),
                "turn_retry_max" => {
                    g.turn_retry_max = Some(number(
                        value,
                        line_no,
                        "turn_retry_max must be a number",
                    )?)
                }
                "turn_retry_backoff_ms" => {
                    g.turn_retry_backoff_ms = Some(number(
                        value,
                        line_no,
                        "turn_retry_backoff_ms must be a number",
                    )?)
                }
                "idle_timeout_secs" => {
                    g.idle_timeout_secs = Some(number(
                        value,
                        line_no,
                        "idle_timeout_secs must be a number",
                    )?)
                }
                "default_approve" => g.default_approve = Some(boolean(value)?),
                "approve_timeout_secs" => {
                    g.approve_timeout_secs = Some(number(
                        value,
                        line_no,
                        "approve_timeout_secs must be a number",
                    )?)
                }
                other => {
                    return Err(format!(
                        "line {}: unknown key `{}` in [general] (known: default_harness, return_key, status_hint, session_prefix, orchestrator_session, socket, brief, brief_extra, max_depth, restore_on_start, turn_retry_max, turn_retry_backoff_ms, idle_timeout_secs, default_approve, approve_timeout_secs)",
                        line_no, display_safe(other, false)
                    ))
                }
            }
        }
        Section::Harness(name) => {
            let h = layer
                .harnesses
                .iter_mut()
                .find(|h| &h.name == name)
                .expect("harness section exists");
            match key.as_str() {
                "label" => h.label = Some(string(value)?),
                "command" => h.command = Some(string(value)?),
                "args" => h.args = Some(array(value)?),
                "prompt" => h.prompt = Some(string(value)?),
                "brief_args" => h.brief_args = Some(array(value)?),
                "resume_args" => h.resume_args = Some(array(value)?),
                "model_args" => h.model_args = Some(array(value)?),
                "models" => h.models = Some(array(value)?),
                "models_command" => h.models_command = Some(array(value)?),
                "models_json_key" => h.models_json_key = Some(string(value)?),
                "models_column" => h.models_column = Some(column(value)?),
                "models_skip_lines" => h.models_skip_lines = Some(column(value)?),
                "enabled" => h.enabled = Some(boolean(value)?),
                other => {
                    return Err(format!(
                        "line {}: unknown key `{}` in harness `{}` (known: label, command, args, prompt, brief_args, resume_args, model_args, models, models_command, models_json_key, models_column, models_skip_lines, enabled)",
                        line_no, display_safe(other, false), display_safe(name, false)
                    ))
                }
            }
        }
        Section::Root => {
            // A config.toml has no root keys: they belong to a plugin manifest.
            // Reject them loudly instead of swallowing them into `layer.plugin`,
            // where `apply` never reads them.
            if !allow_root_keys {
                return Err(format!(
                    "line {}: key `{}` is not valid at the root of config.toml (root keys belong to a plugin manifest; use [general] or [harnesses.NAME])",
                    line_no,
                    display_safe(&key, false)
                ));
            }
            let p = &mut layer.plugin;
            match key.as_str() {
                "name" => p.name = Some(string(value)?),
                "kind" => p.kind = Some(string(value)?),
                "description" => p.description = Some(string(value)?),
                "command" => p.command = Some(array(value)?),
                "requires" => p.requires = Some(array(value)?),
                "enabled" => p.enabled = Some(boolean(value)?),
                "mcp" => p.mcp = Some(string(value)?),
                "engines" => p.engines = Some(string(value)?),
                "schema_version" => {
                    p.schema_version = Some(number(
                        value,
                        line_no,
                        "schema_version must be a non-negative whole number",
                    )?)
                }
                "interval" => {
                    p.interval = Some(number(
                        value,
                        line_no,
                        "interval must be a non-negative whole number",
                    )?)
                }
                other => {
                    return Err(format!(
                        "line {}: unknown key `{}` in plugin (known: schema_version, name, kind, description, command, requires, enabled, mcp, engines, interval)",
                        line_no,
                        display_safe(other, false)
                    ))
                }
            }
        }
        Section::Hook(hook) => {
            let p = &mut layer.plugin;
            // The section name is the hook: `[hooks.status] doctor = [...]` is
            // a typo, not a doctor hook.
            if key.as_str() != hook.as_str() {
                return Err(format!(
                    "line {}: key `{}` does not match [hooks.{}]",
                    line_no,
                    display_safe(&key, false),
                    display_safe(hook, false)
                ));
            }
            match key.as_str() {
                "status" => p.hooks.status = Some(array(value)?),
                "install" => p.hooks.install = Some(array(value)?),
                "doctor" => p.hooks.doctor = Some(array(value)?),
                "spawn" => p.hooks.spawn = Some(array(value)?),
                "mcp" => p.hooks.mcp = Some(array(value)?),
                other => {
                    return Err(format!(
                        "line {}: unknown key `{}` in [hooks.{}] (known: {})",
                        line_no,
                        display_safe(other, false),
                        display_safe(hook, false),
                        crate::plugin::Hooks::ALL.join(", ")
                    ))
                }
            }
        }
    }
    Ok(())
}

fn bracket_depth(value: &str) -> i32 {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        // Only basic (double-quoted) strings honor a backslash; a literal
        // single-quoted string has no escapes, matching split_line and unquote.
        if ch == '\\' && quote == Some('"') {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
    }
    depth
}

enum Section {
    Root,
    General,
    Harness(String),
    Hook(String),
}

/// Split one config line in a single pass: strip a trailing `#` comment
/// (respecting quotes and backslash escapes inside them) and locate the first
/// unquoted `=`. Returns the comment-free line, trimmed, plus the key/value
/// slices when the line is an assignment. A blank or comment-only line yields
/// `("", None)`; a section header (`[name]`) yields the header text and `None`,
/// and the caller keeps its own `starts_with('[')` branch.
///
/// The slices borrow `raw`, so the hot path of `parse` allocates nothing; only
/// the multi-line array join still builds a `String`.
fn split_line(raw: &str) -> (&str, Option<(&str, &str)>) {
    let bytes = raw.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut eq: Option<usize> = None;
    let mut end = bytes.len();
    for (i, &c) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            // TOML literal (single-quoted) strings have no escapes; only
            // basic (double-quoted) strings honor a backslash.
            if q == b'"' && c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'#' => {
                end = i;
                break;
            }
            b'=' if eq.is_none() => eq = Some(i),
            _ => {}
        }
    }
    // Trim by byte offsets rather than `trim()`, so the `=` index stays valid.
    let head = &raw[..end];
    let line = head.trim();
    let start = head.len() - head.trim_start().len();
    let assignment = eq.map(|i| {
        let i = i - start;
        (&line[..i], &line[i + 1..])
    });
    (line, assignment)
}