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
mod feed;
mod feedback;
mod harness;
mod help;
mod inbox;
mod lock;
mod log;
mod master;
mod mcp;
mod mcpconfig;
mod messages;
mod objective;
mod policy;
mod registry;
mod robustness;
mod skill;
mod term;
mod tmux;
mod tui;
mod util;
mod worker;

use std::env;

// `commands::doctor` resolves its socket through the crate root; the logic now
// lives in `cli`, so re-export it here to keep `crate::socket_for` valid.
pub use crate::cli::socket_for;

fn main() {
    let started = std::time::Instant::now();
    // args_os, not args: a path or worker name carrying non-UTF8 bytes makes
    // args() panic before dispatch. Lossy conversion keeps mx running.
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // One history line per invocation: the audit trail of every tool launched
    // through mx, in every project. The matching `exit` line carries the code
    // and duration, so a report can pair a call with its outcome. Free-text
    // argv values (a `--task` brief, a sent message, feedback text) are
    // redacted to length+hash by `redact_argv` (LOG-02): the history is a
    // long-lived cross-project file and must not persist pasted tasks or
    // secrets that happened to ride in argv.
    log::history("call", &log::redact_argv(&args));
    match cli::run(&args) {
        Ok(code) => {
            log::history(
                "exit",
                &format!("code={} ms={}", code, started.elapsed().as_millis()),
            );
            std::process::exit(code)
        }
        Err(err) => {
            // The error can embed a worker name, a session, a socket or a file
            // path read from a record; keep the usage text's line breaks but
            // drop escapes so a poisoned record cannot type to the terminal.
            let text = util::display_safe(&err, true);
            log::error("cli", &text);
            eprintln!("mx: {text}");
            log::history(
                "exit",
                &format!("code=1 ms={}", started.elapsed().as_millis()),
            );
            std::process::exit(1);
        }
    }
}
