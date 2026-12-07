//! The JSON line one delivered message records as.

use crate::registry;

/// One delivered message, as `worker::send` records it. Every field is
/// always written: a reader parses this shape, so a key that disappears
/// when it is empty turns a read into a presence check.
pub(crate) fn line(to: &str, from: &str, text: &str) -> String {
    format!(
        "{{\"kind\":\"message\",\"ts\":{},\"from\":{},\"to\":{},\"text\":{}}}",
        crate::util::now_secs(),
        registry::json_string(from),
        registry::json_string(to),
        // `json_string` escapes \n and \r, so a multiline message still
        // records as one physical line and the reader keeps its line
        // numbering.
        registry::json_string(text)
    )
}
