//! Line counts for the two durable channels a worker writes: the outbox
//! (`OUTBOX.jsonl`) and the message log (`<stem>.messages.jsonl`).
//!
//! The dashboard shows an unread badge per row, so it needs to know how much
//! each channel holds. Counting lines by reading both files on every refresh
//! would put a read of every worker's history on the 2 s path; this module
//! keeps the count from the previous pass and reads only the bytes appended
//! since then. A pass with nothing new therefore costs one `stat` per file per
//! worker — two syscalls per worker per 2 s, which is the budget at 1000
//! workers — and reads nothing.

mod count;
mod counter;
#[cfg(test)]
mod tests;

pub(crate) use counter::Counter;

use std::sync::Arc;

/// One worker's channels, as the refresh pass reports them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Feed {
    /// The worker's name, shared with the memo's key: a pass clones this
    /// `Arc` (a refcount bump) rather than allocating a fresh `String` per
    /// worker per pass.
    pub name: Arc<str>,
    /// Lines in the outbox plus lines in the message log.
    pub lines: u64,
    /// Whether the channels gained at least one line this pass. An idle pass
    /// reports `false` for every worker, so a caller can skip the one read that
    /// is not a count (the result head) without re-deriving growth from the
    /// cumulative `lines`.
    pub grew: bool,
}

/// What one pass asked of the filesystem. Every field is a plain counter, so
/// recording it costs no allocation on the per-worker path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cost {
    /// `lstat` calls (`fs::symlink_metadata`), one per channel per worker by
    /// design: the path itself must be checked, not only its target.
    pub stats: usize,
    /// Files actually opened, including the whole-file read of a recount.
    pub opened: usize,
    /// Bytes read out of those files.
    pub bytes_read: u64,
}
