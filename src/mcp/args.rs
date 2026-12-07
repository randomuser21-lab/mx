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
