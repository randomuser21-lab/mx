//! Command-line dispatch: global-option parsing, the top-level verb router and
//! the helpers that turn argv into a resolved project root and tmux socket.
//!
//! Split out of `main.rs` so the crate root stays a thin `main` plus module
//! declarations. Behaviour and output are unchanged.

mod dispatch;
mod globals;
mod plugin_cli;
mod resolve_root;
mod socket;

pub use dispatch::run;
pub use socket::socket_for;