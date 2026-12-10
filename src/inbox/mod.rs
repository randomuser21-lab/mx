//! Worker inbox: read the JSONL outbox a worker writes.
//!
//! A worker leaves messages for its orchestrator in
//! `<worker dir>/sandbox/<worker name>/OUTBOX.jsonl`, one JSON value per line,
//! appended by the worker. `mx worker inbox` returns the complete lines that
//! appeared since the last read *by that reader* and remembers where it
//! stopped in a cursor file under the project state dir. Cursors are keyed by
//! (emitting worker, reader): the legacy default reader keeps the historical
//! per-worker file, each named (resolved-caller) reader gets its own file and
//! lock, so two parents reading the same worker advance independently.
//! Delivery is at-least-once, never exactly-once: the pending API
//! (`read_pending_for_reader`) saves the cursor only when the caller commits
//! after delivering the lines, and a crash between delivery and commit
//! replays them on the next read by the same reader. The per-pair flock is
//! held from load until commit/drop, so concurrent reads by the same reader
//! do not duplicate. Rotation to `.1` is detected through the persisted
//! channel generation fingerprint, the unread `.1` tail is drained when its
//! provenance is provable, and the fresh file is then read from its start
//! (see `read.rs` for the full contract). The outbox is append-only:
//! `mx worker submit-result` adds one line, and nothing here ever truncates
//! or deletes the file, because the cursor is what records how much of it a
//! reader has consumed.
//!
//! The module is split by concern: [`base64`] (the opaque cursor codec),
//! [`cursor`] (the cursor type, its file format, per-reader keys/paths, the
//! per-pair lock and the orphan sweep), [`line`] (the line/result/outcome
//! shapes and their JSON rendering), [`path`] (the outbox path), [`append`]
//! (append-only writes and rotation) and [`read`] (the channel scan and
//! pending-commit protocol). The public surface is re-exported here so
//! `crate::inbox::X` keeps working.

mod append;
mod base64;
mod cursor;
mod line;
mod path;
mod read;

#[cfg(test)]
mod tests;

pub(crate) use append::append_line;
pub(crate) use cursor::{
    cursor_path, cursor_path_for_reader, gc_cursors, remove_cursor, remove_cursor_for_reader,
    Cursor, ReaderKey,
};
pub(crate) use line::{result_line, InboxLine, Options, Outcome, ResultLine};
pub(crate) use path::{has_outbox, outbox_path};
pub(crate) use read::{read, PendingRead};

pub(crate) use append::{append_line_path, rotate_past};
pub(crate) use line::MAX_ARTIFACT;
pub(crate) use path::outbox_path_into_buf;
pub(crate) use read::{
    read_channel, read_channel_pending, read_for_reader, read_pending_for_reader,
};
