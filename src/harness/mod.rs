//! The harness layer: one identity type plus one file per built-in.
//!
//! A built-in is a single [`Builtin`] value (in `builtins/<name>.rs`) that
//! bundles everything mx needs to launch, wire and install it: its
//! [`HarnessSpec`] (the launch command line), its [`HarnessDriver`] (spawn
//! plan, MCP wiring, install, login check) and its doctor wiring path. Adding a
//! harness is one new file plus one `mod` line and one entry in
//! [`BUILTINS`]; removing one is the reverse. There is no separate enum to keep
//! in sync: a `&'static Builtin` is the identity.
//!
//! - [`builtins`] — the per-harness files and the [`BUILTINS`] registry.
//! - [`ctx`] — the spawn context, the plan, the capability enums and the
//!   [`HarnessDriver`] trait.

pub(crate) mod builtins;
mod ctx;
#[cfg(test)]
mod tests;

pub(crate) use builtins::omp::omp_session_dir;
pub(crate) use builtins::{builtin_names, from_name, Builtin, BUILTINS};
pub(crate) use ctx::{HarnessCtx, TaskDelivery};
