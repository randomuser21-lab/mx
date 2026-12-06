//! Stdio transport: bounded line reads, response writes, and the blocking-call
//! detector that lets [`Server::run`](super::Server::run) keep reading while a
//! long tool runs on its own thread.
use super::jsonrpc::{obj_get, Value};
use std::io::{BufRead, Write};

/// True when a request is one of the tools that blocks for a long time, so
/// [`Server::run`](super::Server::run) must not wait for it before reading the
/// next line.
pub(super) fn blocks_the_loop(request: &Option<Value>) -> bool {
    let Some(value) = request.as_ref() else {
        return false;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    if obj_get(obj, "method").and_then(Value::as_str) != Some("tools/call") {
        return false;
    }
    matches!(
        obj_get(obj, "params")
            .and_then(Value::as_object)
            .and_then(|params| obj_get(params, "name"))
            .and_then(Value::as_str),
        Some("wait_workers") | Some("spawn_team")
    )
}

/// Read one newline-terminated line from `reader`, refusing a line longer than
/// `cap` bytes.
///
/// `BufRead::lines()` grows its buffer without limit, so a peer that never
/// sends `\n` (a bug, or a hostile harness) would make the process OOM. This
/// peeks the buffered bytes, consumes only up to the first newline, and errors
/// once the pending line would cross `cap` - the trailing `\n` and a `\r` are
/// stripped the way `lines()` did. `Ok(None)` is a clean end of input.
pub(super) fn read_line<R: BufRead>(reader: &mut R, cap: usize) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            // End of input: a final line without a newline is still a line.
            return Ok(if buf.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&buf).into_owned())
            });
        }
        let take = available
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(available.len());
        if buf.len() + take > cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("input line exceeds {} bytes", cap),
            ));
        }
        let ended = available[take - 1] == b'\n';
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if ended {
            // Drop the trailing newline and an optional carriage return.
            if buf.last() == Some(&b'\n') {
                buf.pop();
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
    }
}

/// Write one response line. The lock covers body and newline together: a
/// blocking tool answering on its own thread must not slip between them.
pub(super) fn write_response(response: Option<&str>) -> Result<(), String> {
    let Some(response) = response else {
        return Ok(());
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    out.write_all(response.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .and_then(|_| out.flush())
        .map_err(|e| format!("cannot write MCP output: {}", e))
}
