use super::value::{parse_array, parse_bool, parse_string, unquote};
use super::{HarnessLayer, Layer, Theme};
use crate::util::display_safe;
use std::collections::HashMap;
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
            display_safe(&e, false)
        )
    })
}

pub(super) fn parse(content: &str) -> Result<Layer, String> {
    parse_inner(content)
}

fn parse_inner(content: &str) -> Result<Layer, String> {
    let mut layer = Layer::default();
    let mut section = Section::Root;
    let mut pending: Option<(usize, String)> = None;
    // A repeated section or key is a config mistake, not last-wins: TOML
    // forbids both, so remember where each was first defined to reject a
    // repeat with its own line (and point back at the first definition).
    let mut seen_general: Option<usize> = None;
    let mut seen_notifications: Option<usize> = None;
    let mut seen_harnesses: HashMap<String, usize> = HashMap::new();
    let mut seen_keys: HashMap<String, usize> = HashMap::new();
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
                let (key, value) =
                    assignment.ok_or_else(|| format!("line {start_line}: expected key = value"))?;
                apply_value(&mut layer, &section, &mut seen_keys, key, value, start_line)?;
            }
            continue;
        }
        if line.starts_with('[') {
            // The header ends at the first `]` outside a quoted name. Text
            // after it used to be ignored (`[general] junk` parsed as
            // `[general]`); reject it instead, like the parser already
            // rejects trailing text after a closing quote. A trailing
            // comment never reaches here: `split_line` already stripped it.
            let end =
                section_end(line).ok_or_else(|| format!("line {line_no}: unterminated section"))?;
            let inner = line[1..end].trim();
            let trailing = line[end + 1..].trim();
            if !trailing.is_empty() {
                return Err(format!(
                    "line {line_no}: unexpected text after section header [{}]: `{}`",
                    display_safe(inner, false),
                    display_safe(trailing, false)
                ));
            }
            if inner == "general" {
                if let Some(first) = seen_general {
                    return Err(format!(
                        "line {line_no}: duplicate section [general] (first defined at line {first})"
                    ));
                }
                seen_general = Some(line_no);
                section = Section::General;
            } else if inner == "notifications" {
                if let Some(first) = seen_notifications {
                    return Err(format!(
                        "line {line_no}: duplicate section [notifications] (first defined at line {first})"
                    ));
                }
                seen_notifications = Some(line_no);
                section = Section::Notifications;
            } else if let Some(name) = inner.strip_prefix("harnesses.") {
                let name = unquote(name.trim()).map_err(|e| format!("line {line_no}: {e}"))?;
                if name.is_empty() {
                    return Err(format!("line {line_no}: empty harness name"));
                }
                // Preserve the name as written: a custom harness name may
                // carry meaningful casing (and `display_safe` callers render
                // it), so only the duplicate-section key is lowercased.
                // That keeps `[harnesses.Claude]` followed by
                // `[harnesses.claude]` a duplicate, while `Config::apply`
                // matches case-insensitively (`eq_ignore_ascii_case`) so a
                // layer naming `Claude` overlays the built-in `claude`
                // instead of pushing a ghost.
                let seen_key = name.to_ascii_lowercase();
                if let Some(first) = seen_harnesses.get(&seen_key) {
                    return Err(format!(
                        "line {line_no}: duplicate section [harnesses.{}] (first defined at line {first})",
                        display_safe(&name, false)
                    ));
                }
                seen_harnesses.insert(seen_key, line_no);
                layer.harnesses.push(HarnessLayer {
                    name: name.clone(),
                    ..HarnessLayer::default()
                });
                section = Section::Harness(name);
            } else {
                return Err(format!(
                    "line {}: unknown section [{}] (expected [general], [notifications] or [harnesses.NAME])",
                    line_no,
                    display_safe(inner, false)
                ));
            }
            continue;
        }
        let (key, value) =
            assignment.ok_or_else(|| format!("line {line_no}: expected key = value"))?;
        if value.trim_start().starts_with('[') && bracket_depth(value) > 0 {
            // The only allocation left on this path: a multi-line array joins
            // its lines into one buffer until the brackets balance.
            pending = Some((line_no, line.to_string()));
            continue;
        }
        apply_value(&mut layer, &section, &mut seen_keys, key, value, line_no)?;
    }
    if let Some((line_no, _)) = pending {
        return Err(format!("line {line_no}: unterminated array"));
    }
    Ok(layer)
}

/// Byte index of the `]` that closes a `[section]` header, ignoring a `]` that
/// sits inside a quoted name. Text after the closing bracket is not part of the
/// header; the caller rejects any non-blank trailing text.
fn section_end(line: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote == Some('"') && c == '\\' {
            escaped = true;
            continue;
        }
        match c {
            '"' | '\'' if quote.is_none() => quote = Some(c),
            '"' | '\'' if quote == Some(c) => quote = None,
            ']' if quote.is_none() => return Some(idx),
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
        .map_err(|_| format!("line {line_no}: {what}"))
}

/// The keys each section accepts, in the order the error message lists them.
/// The match arms below are the parser; these arrays are the diagnostic. They
/// live side by side so a new key is one edit, not a format string nobody
/// reads, and the test below probes every advertised name back through the
/// parser.
const GENERAL_KEYS: &[&str] = &[
    "default_harness",
    "return_key",
    "status_hint",
    "session_prefix",
    "orchestrator_session",
    "socket",
    "brief",
    "brief_extra",
    "max_depth",
    "restore_on_start",
    "turn_retry_max",
    "turn_retry_backoff_ms",
    "idle_timeout_secs",
    "default_approve",
    "approve_timeout_secs",
    "theme",
];

const NOTIFICATIONS_KEYS: &[&str] = &["on_worker_finish"];

const HARNESS_KEYS: &[&str] = &[
    "label",
    "command",
    "args",
    "prompt",
    "brief_args",
    "resume_args",
    "model_args",
    "models",
    "models_command",
    "models_json_key",
    "models_column",
    "models_skip_lines",
    "enabled",
];

/// Reject a repeated key in the same section instead of letting the
/// second assignment silently overwrite the first (TOML forbids it).
/// Comparing the unquoted key makes `"command"` and `command` collide,
/// as they should. Root keys are exempt: `apply_value` rejects every
/// one of them with its own message, duplicate or not.
fn refuse_repeated_key(
    section: &Section,
    seen_keys: &mut HashMap<String, usize>,
    key: &str,
    line_no: usize,
) -> Result<(), String> {
    let (section_id, where_in) = match section {
        Section::General => ("general".to_string(), "[general]".to_string()),
        Section::Notifications => ("notifications".to_string(), "[notifications]".to_string()),
        Section::Harness(name) => (
            format!("harnesses.{name}"),
            format!("harness `{}`", display_safe(name, false)),
        ),
        Section::Root => return Ok(()),
    };
    let seen_key = format!("{section_id}\0{key}");
    if let Some(first) = seen_keys.get(&seen_key) {
        return Err(format!(
            "line {line_no}: duplicate key `{}` in {where_in} (first defined at line {first})",
            display_safe(key, false)
        ));
    }
    seen_keys.insert(seen_key, line_no);
    Ok(())
}

fn apply_value(
    layer: &mut Layer,
    section: &Section,
    seen_keys: &mut HashMap<String, usize>,
    raw_key: &str,
    value: &str,
    line_no: usize,
) -> Result<(), String> {
    let key = unquote(raw_key.trim()).map_err(|e| format!("line {line_no}: {e}"))?;
    refuse_repeated_key(section, seen_keys, &key, line_no)?;
    // Each helper parses `value` and tags any error with its line, so the match
    // arms below read as `field = Some(kind(value)?)` without repeating the
    // `map_err` boilerplate.
    let string = |v: &str| parse_string(v).map_err(|e| format!("line {line_no}: {e}"));
    let boolean = |v: &str| parse_bool(v).map_err(|e| format!("line {line_no}: {e}"));
    let array = |v: &str| parse_array(v).map_err(|e| format!("line {line_no}: {e}"));
    let column = |v: &str| {
        v.trim().parse::<usize>().map_err(|e| {
            format!(
                "line {line_no}: models_column and models_skip_lines must be non-negative whole numbers (models_column is 1-based, 0 = off): {e}"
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
                    g.max_depth = Some(number(value, line_no, "max_depth must be a number")?);
                }
                "restore_on_start" => g.restore_on_start = Some(boolean(value)?),
                "turn_retry_max" => {
                    g.turn_retry_max =
                        Some(number(value, line_no, "turn_retry_max must be a number")?);
                }
                "turn_retry_backoff_ms" => {
                    g.turn_retry_backoff_ms = Some(number(
                        value,
                        line_no,
                        "turn_retry_backoff_ms must be a number",
                    )?);
                }
                "idle_timeout_secs" => {
                    g.idle_timeout_secs = Some(number(
                        value,
                        line_no,
                        "idle_timeout_secs must be a number",
                    )?);
                }
                "default_approve" => g.default_approve = Some(boolean(value)?),
                "approve_timeout_secs" => {
                    g.approve_timeout_secs = Some(number(
                        value,
                        line_no,
                        "approve_timeout_secs must be a number",
                    )?);
                }
                "theme" => {
                    g.theme = Some(match string(value)?.as_str() {
                        "auto" => Theme::Auto,
                        "dark" => Theme::Dark,
                        "light" => Theme::Light,
                        _ => {
                            return Err(format!(
                                "line {line_no}: theme must be \"auto\", \"dark\" or \"light\""
                            ))
                        }
                    });
                }
                other => {
                    return Err(format!(
                        "line {}: unknown key `{}` in [general] (known: {})",
                        line_no,
                        display_safe(other, false),
                        GENERAL_KEYS.join(", ")
                    ))
                }
            }
        }
        Section::Notifications => match key.as_str() {
            "on_worker_finish" => {
                layer.notifications.on_worker_finish = Some(string(value)?);
            }
            other => {
                return Err(format!(
                    "line {}: unknown key `{}` in [notifications] (known: {})",
                    line_no,
                    display_safe(other, false),
                    NOTIFICATIONS_KEYS.join(", ")
                ))
            }
        },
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
                        "line {}: unknown key `{}` in harness `{}` (known: {})",
                        line_no,
                        display_safe(other, false),
                        display_safe(name, false),
                        HARNESS_KEYS.join(", ")
                    ))
                }
            }
        }
        Section::Root => {
            // A config.toml has no root keys: every key lives in a section.
            // Reject them loudly instead of silently ignoring them.
            return Err(format!(
                "line {}: key `{}` is not valid at the root of config.toml (use [general] or [harnesses.NAME])",
                line_no,
                display_safe(&key, false)
            ));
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
    Notifications,
    Harness(String),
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

#[cfg(test)]
mod tests {
    use super::parse;
    use crate::config::Config;

    #[test]
    fn harness_name_case_overlays_the_builtin_claude() {
        // `[harnesses.Claude]` (capital C) must overlay the built-in
        // `claude`, not create a separate ghost entry that leaves the
        // built-in's command untouched. Parsing preserves the written
        // casing; the case-insensitive match happens in `Config::apply`.
        let layer = parse("[harnesses.Claude]\ncommand = \"/opt/claude-custom\"\n").unwrap();
        assert_eq!(layer.harnesses[0].name, "Claude");
        let mut cfg = Config::default();
        let builtin_count = cfg.harnesses.len();
        let builtin = cfg.harness("claude").unwrap().clone();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert_eq!(cfg.harnesses.len(), builtin_count);
        assert!(!cfg.harnesses.iter().any(|h| h.name == "Claude"));
        let claude = cfg.harness("claude").unwrap();
        assert_eq!(claude.command, "/opt/claude-custom");
        // Untouched fields still come from the built-in, not from the
        // empty defaults a ghost entry would have been pushed with.
        assert_eq!(claude.label, builtin.label);
        assert_eq!(claude.brief_args, builtin.brief_args);
        assert_eq!(claude.model_args, builtin.model_args);
        assert_eq!(claude.models, builtin.models);
    }

    #[test]
    fn harness_name_case_disabled_overlays_the_builtin_claude() {
        // `enabled = false` under `[harnesses.Claude]` must disable the
        // built-in `claude`; a ghost would leave the built-in enabled.
        let layer = parse(
            "[general]\ndefault_harness = \"codex\"\n\n[harnesses.Claude]\nenabled = false\n",
        )
        .unwrap();
        let mut cfg = Config::default();
        let builtin_count = cfg.harnesses.len();
        cfg.apply(layer);
        cfg.normalize().unwrap();
        assert_eq!(cfg.harnesses.len(), builtin_count);
        assert_eq!(
            cfg.harnesses
                .iter()
                .filter(|h| h.name.eq_ignore_ascii_case("claude"))
                .count(),
            1
        );
        assert!(cfg.harness("claude").is_none());
        assert!(!cfg.enabled_harnesses().any(|h| h.name == "claude"));

        // The case-insensitive duplicate key makes a case-variant repeat
        // a duplicate section, like any repeated `[harnesses.claude]` header.
        let err =
            parse("[harnesses.Claude]\ncommand = \"a\"\n[harnesses.claude]\ncommand = \"b\"\n")
                .unwrap_err();
        assert!(
            err.contains("duplicate section [harnesses.claude]"),
            "got: {err}"
        );
    }

    #[test]
    fn harness_name_case_is_preserved_for_a_custom_name() {
        // A custom name is display data: parsing must not lowercase it.
        // Only built-in identity is case-insensitive (in `Config::apply`).
        let layer = parse("[harnesses.MyTool]\ncommand = \"/opt/my-tool\"\n").unwrap();
        assert_eq!(layer.harnesses[0].name, "MyTool");
    }
}
