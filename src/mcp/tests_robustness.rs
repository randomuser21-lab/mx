//! Robustness tests for the MCP server: hostile envelopes must error, not panic.
use super::*;
use super::io::read_line;

/// Hostile JSON-RPC envelopes must get a well-formed error, never a panic.
#[test]
fn malformed_requests_never_panic() {
    let mut server = Server::new(
        std::path::PathBuf::from("/tmp"),
        Config::default(),
        Tmux::default(),
    );
    // Unparseable line -> parse error response.
    assert!(server.handle_line(None).unwrap().contains("-32700"));
    // Non-object request.
    assert!(server
        .handle_line(Value::parse("[1,2,3]").ok())
        .unwrap()
        .contains("-32600"));
    // Object id is malformed, not answered with id:null.
    assert!(server
        .handle_line(Value::parse(
            "{\"jsonrpc\":\"2.0\",\"id\":{\"x\":1},\"method\":\"ping\"}"
        )
        .ok())
        .unwrap()
        .contains("-32600"));
    // Wrongly typed tool arguments fail as tool errors, not panics.
    let bad_args = server
        .handle_line(Value::parse(
            "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\",\"params\":{\"name\":\"read_worker\",\"arguments\":{\"name\":42}}}",
        )
        .ok())
        .unwrap();
    assert!(bad_args.contains("\"isError\":true"), "{bad_args}");
    // A notification (no id) gets no response.
    assert!(server
        .handle_line(Value::parse(
            "{\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":{\"name\":\"list_workers\",\"arguments\":{}}}"
        )
        .ok())
        .is_none());
}

/// A line past the 8 MiB cap is refused instead of growing without end.
#[test]
fn oversized_input_line_is_refused() {
    let huge = "x".repeat(9 * 1024 * 1024);
    let mut input = std::io::BufReader::new(huge.as_bytes());
    assert!(read_line(&mut input, 8 * 1024 * 1024).is_err());
}