//! Worker record registry: the on-disk store, the listing/memo pass, the
//! status-channel merge and the JSON readers/writers.
//!
//! Split into submodules, each a single concern:
//! - [`record`] — the [`Worker`] struct and value interning.
//! - [`mod@lock`] — the advisory project lock and state-directory hygiene.
//! - [`scan`] — low-level JSON scanning primitives shared by both readers.
//! - [`record_io`] — reading a record off disk (`Scan`, `read_worker`).
//! - [`json`] — the materialising [`Json`] value and `json_string` helpers.
//! - [`mod@write`] — the record's JSON serialisation (`to_json`).
//! - [`result`] — which outbox result line speaks for a worker.
//! - [`tree`] — depth-first [`tree_order`](tree::tree_order).
//! - [`snapshot`] — the listing pass and its per-record memo.
//! - [`store`] — `find`/`save`/`update`/`remove`.
//! - [`status`] — the per-worker status channel and its merge.

pub(crate) mod events;
mod health;
mod json;
mod lock;
mod record;
mod record_io;
pub(crate) mod result;
mod scan;
mod snapshot;
mod status;
mod store;
mod tree;
mod write;

pub(crate) use health::Health;
pub(crate) use json::{json_string, json_string_into, Json};
pub(crate) use lock::{ensure_state, lock, workers_dir, RegistryLock};
#[cfg(test)]
pub(crate) use lock::{reset_workers_dir_calls, workers_dir_calls};
pub(crate) use record::{
    can_transition, is_finished_status, is_terminal_status, new_conversation_id,
    new_incarnation_token, Launch, TransitionVia, TurnRecheck, Worker, KNOWN_STATUSES,
    SETTABLE_STATUSES,
};
// Re-exported so every existing `registry::file_stem` call site keeps its
// spelling; the derivation itself lives in `util` (`src/util/file_stem.rs`).
pub(crate) use crate::util::{file_stem, file_stem_into};
#[cfg(test)]
pub(crate) use crate::util::{file_stem_derivations, reset_file_stem_derivations};
pub(crate) use record_io::read_record;
pub(crate) use snapshot::{list, list_snapshot, Listing};
pub(crate) use status::{merge_status_channels_into, status_channel, write_status_channel};
pub(crate) use store::{
    find, find_with_listing, may_have_record, remove, remove_if_identity, replace_quietly, save,
    save_new, update,
};
pub(crate) use write::{to_json, to_json_line};

#[cfg(test)]
pub(crate) use lock::reset_temp_sweep_for_test;
#[cfg(test)]
pub(crate) use record_io::read_worker;
#[cfg(test)]
pub(crate) use snapshot::reset_corrupt_warning_count;
#[cfg(test)]
pub(crate) use snapshot::{corrupt_warning_count, Remembered, RECORD_STAMPS};
#[cfg(test)]
pub(crate) use store::save_if_identity;
#[cfg(test)]
pub(crate) use tree::tree_order;

#[cfg(test)]
mod escaping_tests;
#[cfg(test)]
mod status_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::sample;
#[cfg(test)]
mod tests_record;
#[cfg(test)]
mod tests_snapshot;
