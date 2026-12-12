//! Command-line dispatch: global-option parsing, the top-level verb router and
//! the helpers that turn argv into a resolved project root and tmux socket.
//!
//! Split out of `main.rs` so the crate root stays a thin `main` plus module
//! declarations. Behaviour and output are unchanged.

mod dispatch;
mod globals;
mod resolve_root;
mod socket;
pub(crate) mod surface;

pub(crate) use dispatch::run;
// Only the `commands` tests ask for the hint; dispatch itself is the caller.
#[cfg(test)]
pub(crate) use dispatch::unimplemented_worker_hint;
pub(crate) use socket::socket_for;
