// Deliberate exceptions to `clippy::pedantic`, each with its reason. The
// crate compiles warning-free under pedantic except for these:
//
// - assert_is_empty: `assert!(x.is_empty())` is the idiomatic emptiness
//   assertion for collections; rewriting each to a typed `assert_eq!` literal
//   would make the tests worse. String emptiness uses `assert_eq!(x, "")`.
// - cast_possible_truncation / cast_possible_wrap / cast_precision_loss /
//   cast_sign_loss: the byte-level parsers (JSON scanner, base64, ANSI keys,
//   sanitizer) and the hash truncations cast deliberately; the crate targets
//   x86_64 (see AGENTS.md), so the pointer-width casts are exact there.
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
#![allow(
    clippy::assert_is_empty,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::large_stack_arrays,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::struct_field_names,
    clippy::struct_excessive_bools,
    clippy::naive_bytecount
)]

mod backend;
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
    // and duration, so a report can pair a call with its outcome.
    log::history("call", &args.join(" "));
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
