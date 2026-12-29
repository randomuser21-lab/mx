// Deliberate exceptions to `clippy::pedantic`, each with its reason. They are
// `#![expect]`, not `#![allow]`: the moment a lint below stops firing, the
// unfulfilled expectation itself becomes a warning, so a stale exception
// cannot outlive the code it excused.
//
// - cast_possible_truncation / cast_possible_wrap / cast_sign_loss: the
//   byte-level parsers (JSON scanner, base64, ANSI keys, sanitizer) and the
//   hash truncations cast deliberately; the crate targets x86_64 (see
//   AGENTS.md), so the pointer-width casts are exact there.
// - large_stack_arrays: the 64 KiB read buffers in `feed` and `inbox` sit on
//   threads with multi-megabyte stacks; boxing them would add a heap round
//   trip per pass for no benefit.
// - too_many_lines: the dispatch tables, the parser loops and the refresh
//   pass are intentionally long, table-style functions whose comments are
//   the documentation of the protocol they implement.
// - similar_names: `lead`/`leaf`, `head`/`read` pairs in tests are the roles
//   they play; renaming would obscure them.
// - struct_field_names: `Winsize` mirrors the C struct it wraps, `ws_` and all.
// - struct_excessive_bools: `config::General` mirrors the documented option
//   surface one bool per flag.
// - naive_bytecount: counting newlines with `filter().count()` is the only
//   way without adding a dependency, and the zero-dependency rule holds.
#![warn(unfulfilled_lint_expectations)]
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::large_stack_arrays,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::struct_field_names,
    clippy::struct_excessive_bools,
    clippy::naive_bytecount
)]
// This one fires only in the test build (the emptiness asserts live there); an
// unconditional expect would sit unfulfilled — and warn — in the non-test unit.
#![cfg_attr(test, expect(clippy::assert_is_empty))]

mod cli;
mod commands;
mod config;
mod dashboard;
mod doc_refs;
mod docs;
mod feed;
mod feedback;
mod harness;
mod identity;
mod inbox;
mod log;
mod messages;
mod objective;
mod registry;
mod robustness;
mod skill;
mod term;
mod tmux;
mod tui;
mod util;
mod vocabulary;
mod worker;

use std::env;
use std::io::Write as _;

/// Whether a panic payload is the `println!` "Broken pipe" the standard library
/// raises when stdout's reader has gone away. Read as a payload and not as a
/// panic type: std has no dedicated type for it.
fn panic_is_closed_stdout(payload: &(dyn std::any::Any + Send)) -> bool {
    payload.downcast_ref::<String>().is_some_and(|msg| {
        msg.starts_with("failed printing to stdout") && msg.contains("Broken pipe")
    })
}

/// Whether a command's error is the bare EPIPE of a writer that streams to
/// stdout itself (the JSON outputs). Every other write names its target in the
/// message, so nothing else reads as exactly this text.
fn error_is_closed_stdout(err: &str) -> bool {
    const EPIPE: i32 = 32;
    err == std::io::Error::from_raw_os_error(EPIPE).to_string()
}

fn main() {
    // args_os, not args: a path or worker name carrying non-UTF8 bytes makes
    // args() panic before dispatch. Lossy conversion keeps mx running.
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // A reader that closes the pipe is not an mx failure: `mx log | head` used
    // to die on a panic, because Rust turns EPIPE on stdout into one. Leave
    // from the hook: the shipped profile aborts right after it, so there is no
    // unwinding to catch. SIGPIPE stays ignored on purpose: restoring it would
    // also kill mx when a child it writes to (`tmux load-buffer`) dies first.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if panic_is_closed_stdout(info.payload()) {
            std::process::exit(0);
        }
        default_hook(info);
    }));
    let (code, err) = match cli::run(&args) {
        Ok(code) => (code, None),
        Err(err) if error_is_closed_stdout(&err) => (0, None),
        Err(err) => (1, Some(err)),
    };
    if let Some(err) = err {
        // The error can embed a worker name, a session, a socket or a file
        // path read from a record; keep the usage text's line breaks but
        // drop escapes so a poisoned record cannot type to the terminal.
        let text = util::display_safe(&err, true);
        log::error("cli", &text);
        // Not `eprintln!`: a closed stderr would panic and lose the exit code.
        let _ = writeln!(std::io::stderr(), "mx: {text}");
    }
    std::process::exit(code);
}
