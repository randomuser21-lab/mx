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
mod events;
mod feed;
mod feedback;
mod harness;
mod inbox;
mod lock;
mod log;
mod master;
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

/// Whether a panic payload is the `println!`/`eprintln!` "Broken pipe" the
/// standard library raises when stdout's reader has gone away. Read as a
/// payload and not as a panic type: std has no dedicated type for it.
fn panic_mentions_broken_pipe(payload: &(dyn std::any::Any + Send)) -> bool {
    payload
        .downcast_ref::<&str>()
        .is_some_and(|msg| msg.contains("Broken pipe"))
        || payload
            .downcast_ref::<String>()
            .is_some_and(|msg| msg.contains("Broken pipe"))
}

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
    // A reader that closes the pipe is not an mx failure: `mx log | head` used
    // to die with "failed printing to stdout: Broken pipe" and exit 101, from
    // every report command, because Rust turns EPIPE into a panic. Silence the
    // hook for that one payload and map it to a clean exit below; every other
    // panic keeps the default hook and the normal failure path.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !panic_mentions_broken_pipe(info.payload()) {
            default_hook(info);
        }
    }));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cli::run(&args)));
    let (code, err) = match outcome {
        Ok(Ok(code)) => (code, None),
        Ok(Err(err)) => (1, Some(err)),
        Err(payload) if panic_mentions_broken_pipe(payload.as_ref()) => (0, None),
        Err(payload) => std::panic::resume_unwind(payload),
    };
    if let Some(err) = err {
        // The error can embed a worker name, a session, a socket or a file
        // path read from a record; keep the usage text's line breaks but
        // drop escapes so a poisoned record cannot type to the terminal.
        let text = util::display_safe(&err, true);
        log::error("cli", &text);
        eprintln!("mx: {text}");
    }
    log::history(
        "exit",
        &format!("code={} ms={}", code, started.elapsed().as_millis()),
    );
    std::process::exit(code);
}
