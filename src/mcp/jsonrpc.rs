//! JSON-RPC 2.0 envelope helpers and the shared `Value` alias.
//!
//! The wire format is line-delimited JSON, so every response is assembled in
//! one buffer and written as a single line. The byte layout is a contract
//! pinned by the tests in [`super::tests`].
use crate::registry;

pub(super) use crate::registry::Json as Value;

pub(super) fn obj_get<'a>(obj: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub(super) fn success(id: &Value, result: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{}}}",
        id_json(id),
        result
    )
}

pub(super) fn error_response(id: &Value, code: i32, message: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{},\"message\":{}}}}}",
        id_json(id),
        code,
        registry::json_string(message)
    )
}

fn id_json(id: &Value) -> String {
    match id {
        Value::Number(n) => n.clone(),
        Value::String(s) => registry::json_string(s),
        _ => "null".to_string(),
    }
}

/// Assemble a `tools/call` result envelope in one buffer.
///
/// Byte-identical to `success(id, &tool_result(text, is_error))`: the JSON-RPC
/// envelope, the content wrapper and the escaped text are pushed in order, so
/// the whole response is one allocation instead of three (`text`, the
/// `tool_result` body, the `success` envelope). The escaper still runs over
/// every byte; what disappears is the two full-size copies and the two
/// `format!` invocations.
/// Like [`tool_success`], but also embeds `structured` (raw JSON) as
/// `structuredContent`, keeping the text block for backward compatibility.
/// `structured` MUST be valid JSON; the callers pass the same JSON they return
/// as text.
pub(super) fn tool_success_structured(
    id: &Value,
    text: &str,
    structured: &str,
    is_error: bool,
) -> String {
    let mut out = String::with_capacity(text.len() + structured.len() + 90);
    out.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
    out.push_str(&id_json(id));
    out.push_str(",\"result\":{\"content\":[{\"type\":\"text\",\"text\":");
    out.push_str(&registry::json_string(text));
    out.push_str("}],\"structuredContent\":");
    out.push_str(structured);
    out.push_str(",\"isError\":");
    out.push_str(if is_error { "true" } else { "false" });
    out.push_str("}}");
    out
}

pub(super) fn tool_success(id: &Value, text: &str, is_error: bool) -> String {
    // ~text.len() + 70: the fixed envelope plus the escaped body. A body that
    // escapes longer than itself (control chars) grows the String once.
    let mut out = String::with_capacity(text.len() + 70);
    out.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
    out.push_str(&id_json(id));
    out.push_str(",\"result\":{\"content\":[{\"type\":\"text\",\"text\":");
    out.push_str(&registry::json_string(text));
    out.push_str("}],\"isError\":");
    out.push_str(if is_error { "true" } else { "false" });
    out.push_str("}}");
    out
}
