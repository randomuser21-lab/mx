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
mod prime;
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
    match cli::run(args) {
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
            eprintln!("mx: {}", text);
            log::history(
                "exit",
                &format!("code=1 ms={}", started.elapsed().as_millis()),
            );
            std::process::exit(1);
        }
    }
}
