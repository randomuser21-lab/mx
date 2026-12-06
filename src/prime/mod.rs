//! Prime Agent session discovery and lifecycle helpers.
//!
//! Prime Agent keeps the conversation in a JSONL transcript, while the daemon
//! uses a short-lived `activeSessionId` to route commands to the resident
//! worker. Only the transcript file and its `sessionId` are durable, so those
//! are the only Prime identity mx stores in a worker record. This module is the
//! single place that talks to the Prime CLI and translates its roster into the
//! statuses mx understands.

mod discover;
mod roster;
mod run_child;
mod snapshot;
mod status;

pub use discover::Discovery;
pub use roster::{load, snapshot, snapshot_fresh, warning_once};
pub use run_child::stop;
pub use snapshot::Snapshot;
pub use status::{has_identity, status_for_row, PrimeStatus};

#[cfg(test)]
mod tests;
