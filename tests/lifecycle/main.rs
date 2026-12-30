#![warn(unfulfilled_lint_expectations)]
// Long scenario functions are the shape of these suites: one test, one
// documented story. The length is the documentation, not a smell.
#![expect(clippy::too_many_lines)]

// One crate with a module per subject, because every file in tests/ links a
// binary of its own. `.config/nextest.toml` names some of these tests by their
// full name, `<module>::<test>`.
#[path = "../common/mod.rs"]
mod common;
mod helpers;

mod approval;
mod cli;
mod end_to_end;
mod kill;
mod list;
mod models;
mod prune;
mod refresh;
mod restart;
mod restore;
mod send;
mod spawn;
mod status;
mod wait;
