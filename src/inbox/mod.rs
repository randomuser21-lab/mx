//! Worker inbox: read the JSONL outbox a worker writes.
//!
//! A worker leaves messages for its orchestrator in
//! `<worker dir>/sandbox/<worker name>/OUTBOX.jsonl`, one JSON value per line,
//! appended by the worker. `mx worker inbox` returns the complete
//! lines that appeared since the last read and remembers where it stopped in
//! a cursor file under the project state dir, so a crash or a restart never
//! loses a message it already returned. Delivery is at-least-once: the cursor
//! read-modify-write is serialized by the project lock, but the file scan is
//! lock-free, so two consumers reading the same worker at once can both load the
//! same cursor and both return the same lines. The cursor itself is monotone
//! (it never rewinds), so a slow reader finishing late cannot replay lines a
//! faster one already consumed. The outbox is append-only: `mx worker
//! submit-result` adds one line, and nothing here ever truncates or deletes the
//! file, because the cursor is what records how much of it has been read.
//!
//! The module is split by concern: [`base64`] (the opaque cursor codec),
//! [`cursor`] (the cursor type, its file format and the orphan sweep), [`line`]
//! (the line/result/outcome shapes and their JSON rendering), [`path`] (the
//! outbox path), [`append`] (append-only writes and rotation) and [`read`] (the
//! channel scan). The public surface is re-exported here so `crate::inbox::X`
//! keeps working.

mod append;
mod base64;
mod cursor;
mod line;
mod path;
mod read;

#[cfg(test)]
mod tests;

pub(crate) use append::append_line;
pub(crate) use cursor::{cursor_path, gc_cursors, remove_cursor, Cursor};
pub(crate) use line::{result_line, InboxLine, Options, Outcome, ResultLine};
pub(crate) use path::{has_outbox, outbox_path};
pub(crate) use read::read;

pub(crate) use append::{append_line_path, rotate_past};
pub(crate) use line::MAX_ARTIFACT;
pub(crate) use path::outbox_path_into_buf;
pub(crate) use read::read_channel;
