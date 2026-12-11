//! Argument extraction helpers shared by the tool handlers.
//!
//! Each one distinguishes an absent optional argument from a wrongly typed one,
//! so a typo fails instead of silently falling back to a default.
use super::jsonrpc::{obj_get, Value};

pub(super) fn string_arg(args: Option<&[(String, Value)]>, key: &str) -> Result<String, String> {
    args.and_then(|a| obj_get(a, key))
        .and_then(Value::as_str)
        .map(std::string::ToString::to_string)
        .ok_or_else(|| format!("missing string argument `{key}`"))
}

/// Distinguish an absent optional argument from a wrongly typed one.
pub(super) fn optional_string_arg(
    args: Option<&[(String, Value)]>,
    key: &str,
) -> Result<Option<String>, String> {
    match args.and_then(|a| obj_get(a, key)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("argument `{key}` must be a string")),
    }
}

/// Distinguish an absent optional integer from a wrongly typed one, the way
/// [`optional_string_arg`] does: a typo must fail, not fall back to a default.
pub(super) fn optional_u64_arg(
    args: Option<&[(String, Value)]>,
    key: &str,
) -> Result<Option<u64>, String> {
    match args.and_then(|a| obj_get(a, key)) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| format!("argument `{key}` must be a positive integer")),
    }
}

/// Distinguish an absent optional boolean from a wrongly typed one.
pub(super) fn optional_bool_arg(
    args: Option<&[(String, Value)]>,
    key: &str,
) -> Result<Option<bool>, String> {
    match args.and_then(|a| obj_get(a, key)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("argument `{key}` must be a boolean")),
    }
}

/// Copy `key` from `args` into `object` when present, preserving order.
pub(super) fn push_opt(
    object: &mut Vec<(String, Value)>,
    args: Option<&[(String, Value)]>,
    key: &str,
) {
    if let Some(value) = args.and_then(|a| obj_get(a, key)) {
        object.push((key.to_string(), value.clone()));
    }
}

/// Required array argument. Returns the elements so a caller can turn each
/// one into its own object; `Value` has no generic array accessor because
/// every existing caller wanted strings.
pub(super) fn array_arg<'a>(
    args: Option<&'a [(String, Value)]>,
    key: &str,
) -> Result<&'a [Value], String> {
    match args.and_then(|a| obj_get(a, key)) {
        None | Some(Value::Null) => Err(format!("argument `{key}` is required")),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(format!("argument `{key}` must be an array")),
    }
}
/// Fields a `spawn_team` member may carry (`workers[i]` in the spec). The
/// top-level `spawn_team` entry in [`TOOL_ARGS`] is the other half of that
/// tool's schema; `team_spec_from_json` reads both lists from here so the
/// MCP gate and the CLI spec parser cannot drift apart.
pub(crate) const SPAWN_TEAM_MEMBER_ARGS: &[&str] =
    &["name", "task", "harness", "model", "memory_mb", "mx_tools"];

/// The one allowed-argument table for every served tool: each entry is
/// exactly the `properties` of that tool's `additionalProperties:false`
/// input schema in `schema.rs` (plus `report_feedback`, served outside the
/// policy gate). `tool_schemas_match_the_arguments_they_accept` pins the
/// equality, so a schema that gains a property the gate would reject — or a
/// gate entry the schema does not advertise — fails the test suite.
const TOOL_ARGS: &[(&str, &[&str])] = &[
    (
        "spawn_worker",
        &[
            "name",
            "harness",
            "task",
            "directory",
            "model",
            "mx_tools",
            "objective",
        ],
    ),
    (
        "spawn_team",
        &[
            "objective",
            "directory",
            "mx_tools",
            "harness",
            "max_in_flight",
            "memory_budget_mb",
            "stream_timeout_secs",
            "workers",
        ],
    ),
    (
        "wait_workers",
        &[
            "names",
            "objective",
            "parent",
            "idle_settle",
            "timeout_seconds",
        ],
    ),
    ("list_workers", &["objective", "parent", "limit", "view"]),
    ("list_models", &["harness"]),
    (
        "read_worker",
        &["name", "inbox", "since", "messages", "response_format"],
    ),
    ("message_worker", &["name", "message"]),
    ("message_parent", &["message"]),
    ("message_children", &["message", "depth"]),
    ("message_objective", &["objective", "parent", "message"]),
    ("set_worker_status", &["name", "status"]),
    ("report_feedback", &["feedback", "context"]),
];

/// The allowed argument names for `tool`, or `None` when this server has no
/// such tool. The unknown-tool path keeps its own error, so callers treat
/// `None` as "nothing to gate" rather than as a rejection.
pub(crate) fn allowed_args(tool: &str) -> Option<&'static [&'static str]> {
    TOOL_ARGS
        .iter()
        .find(|entry| entry.0 == tool)
        .map(|entry| entry.1)
}

/// Reject the first key outside `allowed`, naming the offending field as
/// `display(key)` renders it and suggesting the closest allowed field when
/// one is plausibly the word the caller meant. Only names are checked: an
/// explicit null on a known key stays an absent optional, exactly as the
/// extraction helpers above already read it.
pub(crate) fn check_unknown_fields<'a>(
    keys: impl Iterator<Item = &'a str>,
    allowed: &[&str],
    context: &str,
    display: impl Fn(&str) -> String,
) -> Result<(), String> {
    for key in keys {
        if allowed.contains(&key) {
            continue;
        }
        let suggestion = suggest_field(key, allowed).map_or_else(
            String::new,
            |candidate| format!("; did you mean `{}`?", display(candidate)),
        );
        return Err(format!(
            "unknown argument `{}` {context}{suggestion}",
            display(key)
        ));
    }
    Ok(())
}

/// The central strict gate for MCP calls: every argument of a known tool
/// must be one the served schema advertises. An unknown tool returns `Ok`
/// here so `call_tool` keeps its existing unknown-tool error, and absent
/// arguments (`None`, from a missing or explicit-null `arguments`) pass.
pub(crate) fn validate_tool_args(
    tool: &str,
    args: Option<&[(String, Value)]>,
) -> Result<(), String> {
    let Some(allowed) = allowed_args(tool) else {
        return Ok(());
    };
    let Some(args) = args else {
        return Ok(());
    };
    check_unknown_fields(
        args.iter().map(|(key, _)| key.as_str()),
        allowed,
        &format!("for tool `{tool}`"),
        std::string::ToString::to_string,
    )
}

/// The closest candidate to `token`, by edit distance, when it is plausibly
/// the word the caller meant (distance at most 2, or one is a prefix of the
/// other). Mirrors the private helper in `help` rather than importing it:
/// that one is module-private and speaks in command names, not fields.
fn suggest_field<'a>(token: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let mut best: Option<(&'a str, usize)> = None;
    for &candidate in candidates {
        let distance = edit_distance(token, candidate);
        let plausible = distance <= 2
            || (token.len() >= 2 && candidate.starts_with(token))
            || token.starts_with(candidate);
        if plausible && best.is_none_or(|(_, d)| distance < d) {
            best = Some((candidate, distance));
        }
    }
    best.map(|(candidate, _)| candidate)
}

/// Levenshtein distance over characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut next = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            next.push(
                (next[j] + 1)
                    .min(row[j + 1] + 1)
                    .min(row[j] + usize::from(ca != cb)),
            );
        }
        row = next;
    }
    row[b.len()]
}
