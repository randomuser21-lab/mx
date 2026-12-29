//! The per-worker memo and the scan pass that drives it.
//!
//! A [`Counter`] remembers the last count per worker so a pass reads only what
//! is new; entries for vanished workers are evicted in the same pass.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::inbox;
use crate::messages;
use crate::registry::{result::Stamp, Worker};

use super::count::count;
use super::{Cost, Feed};

#[derive(Clone, Copy, Default)]
pub(super) struct Counted {
    pub(super) bytes: u64,
    /// Complete lines in those bytes, less the ones that were skipped.
    pub(super) lines: u64,
    /// Identity of the file these counts came from (`(dev, ino)`), or `None`
    /// when there was no file. A reused worker name in a different `dir` points
    /// at a different outbox; a differing identity forces a recount instead of
    /// resuming the old file's byte offset in the new one.
    pub(super) id: Option<(u64, u64)>,
    /// Modification time of the file these counts came from, as
    /// `(seconds, nanoseconds)`. Part of the identity, not decoration: with
    /// `bytes` alone a same-inode, same-length rewrite in place (an operator
    /// eliding records, an `fs::write` over the channel) looked unchanged and
    /// kept a stale badge until the file grew. `mtime` unchanged with `bytes`
    /// unchanged is what makes a pass a single `stat` and no open.
    pub(super) mtime: (i64, i64),
    /// `true` when `bytes` is only a sample of the head of a channel that is
    /// over `count::MAX_RECOUNT`: the bytes behind it were never counted, so the
    /// memo is reported as a badge but is never used as a delta base. The next
    /// pass recounts as soon as the channel is back under the cap.
    pub(super) partial: bool,
}

#[derive(Clone, Default)]
pub(super) struct Channels {
    outbox: Counted,
    messages: Counted,
    /// The pass that last saw this worker, so a pass can drop the entries of
    /// records that have gone without rebuilding the map.
    seen: u64,
    /// The worker's name, kept so the reported `Feed` label is a refcount
    /// clone of this allocation rather than a fresh `String` per pass.
    name: Arc<str>,
    /// The `<stem>.messages.jsonl` component for `name`, derived once when the
    /// worker first appears. Deriving it needs a slug, an FNV hash and sixteen
    /// hex digits; doing that for every worker on every 2 s pass was a few ms
    /// of pure CPU on a large registry. The `Arc` keeps cloning this memo entry
    /// (and the label) to refcount bumps.
    log_component: Arc<str>,
}

/// Remembers the last count per worker so a pass reads only what is new.
#[derive(Default)]
pub(crate) struct Counter {
    pub(super) counted: HashMap<Arc<str>, Channels>,
    /// Bumped once per `scan`, so `counted` can be updated in place and the
    /// entries of vanished workers found without a second map.
    generation: u64,
    /// What the most recent pass cost, so "an idle pass reads nothing" is
    /// measured rather than argued.
    cost: Cost,
    /// Bytes this counter has read since it was created, kept for callers that
    /// want the lifetime figure rather than the last pass.
    read: u64,
}

impl Counter {
    /// What the last `scan` cost. A pass over unchanged files reports
    /// `opened == 0, bytes_read == 0` and exactly one `stat` per channel.
    #[cfg(test)]
    pub(crate) fn cost(&self) -> Cost {
        self.cost
    }

    /// Bytes read from channel files so far. Only the tests read it.
    #[cfg(test)]
    pub(crate) fn read_bytes(&self) -> u64 {
        self.read
    }

    /// Count both channels of every worker. Entries for workers that are no
    /// longer listed are dropped in the same pass, so the memo stays the size
    /// of the registry rather than its history.
    pub(crate) fn scan(&mut self, root: &Path, workers: &[Worker]) -> Vec<Feed> {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let mut feed = Vec::with_capacity(workers.len());
        let mut cost = Cost::default();
        // Resolve the workers directory once per pass. `messages::log_path`
        // resolves it per worker, and that resolution canonicalizes the project
        // root (a syscall) and hashes it into fresh strings — 2000 times a pass
        // at 2000 workers, all for the same directory. The scratch buffers are
        // refilled per worker instead of allocated, so an idle pass allocates
        // nothing per worker beyond the `Feed` it reports.
        let workers_dir = crate::registry::workers_dir(root);
        let mut outbox_buf = PathBuf::new();
        let mut log_buf = PathBuf::new();
        for worker in workers {
            // The memo is updated in place: a record that is already counted
            // keeps its key allocation, and the entry is looked up once, so an
            // idle pass allocates nothing per worker beyond the `Feed` it
            // reports. The memo key is an `Arc<str>`; the reported row's label
            // clones that same allocation (a refcount bump) instead of a fresh
            // `String` per worker per pass.
            let name = &*worker.name;
            let (lines, grew, label);
            if let Some(slot) = self.counted.get_mut(name) {
                // Growth is per channel, never the sum: a channel that shrank in
                // the same pass (the message log rotating at 8 MiB is mx's own
                // doing) hid an append on the other one, and `grew == false` is
                // what tells the dashboard it may skip the result-head read. A
                // masked append therefore left a stale result head on the row.
                let (before_outbox, before_messages) = (slot.outbox.lines, slot.messages.lines);
                let (channels, channel_cost) = scan_one(
                    root,
                    worker,
                    slot.clone(),
                    &workers_dir,
                    &mut outbox_buf,
                    &mut log_buf,
                );
                add(&mut cost, channel_cost);
                label = Arc::clone(&channels.name);
                lines = channels.outbox.lines + channels.messages.lines;
                grew = channels.outbox.lines > before_outbox
                    || channels.messages.lines > before_messages;
                *slot = Channels {
                    seen: generation,
                    ..channels
                };
            } else {
                let label_new = Arc::from(name);
                // Derived once for this memo entry, not once per pass: the
                // name is the key, so it cannot change while the entry lives.
                let channels = Channels {
                    name: Arc::clone(&label_new),
                    log_component: messages::log_component(name),
                    ..Channels::default()
                };
                let (channels, channel_cost) = scan_one(
                    root,
                    worker,
                    channels,
                    &workers_dir,
                    &mut outbox_buf,
                    &mut log_buf,
                );
                add(&mut cost, channel_cost);
                lines = channels.outbox.lines + channels.messages.lines;
                grew = lines > 0;
                label = label_new;
                self.counted.insert(
                    Arc::clone(&label),
                    Channels {
                        seen: generation,
                        ..channels
                    },
                );
            }
            feed.push(Feed {
                name: label,
                lines,
                grew,
            });
        }
        // Always evict by generation, not only when the lengths disagree: a
        // registry of constant size with name churn (kill + spawn) keeps
        // `counted.len() == workers.len()` while a dead entry lingers, so a
        // length guard would let the memo grow without bound. The retain is
        // O(registry) and keeps the memo the size of the registry, not its
        // history.
        self.counted
            .retain(|_, channels| channels.seen == generation);
        self.read += cost.bytes_read;
        self.cost = cost;
        feed
    }
}

fn add(total: &mut Cost, one: Cost) {
    total.stats += one.stats;
    total.opened += one.opened;
    total.bytes_read += one.bytes_read;
}

/// Count one worker's two channels, starting from what the previous pass knew.
///
/// `workers_dir` is resolved once per pass by the caller, and the two scratch
/// `PathBuf`s are refilled per worker rather than allocated, so the per-worker
/// path builds no `PathBuf`, `String` or file stem.
fn scan_one(
    root: &Path,
    worker: &Worker,
    previous: Channels,
    workers_dir: &Path,
    outbox_buf: &mut PathBuf,
    log_buf: &mut PathBuf,
) -> (Channels, Cost) {
    // Borrow the worker's name for the outbox path instead of allocating a
    // component `String` per worker per pass (see `inbox::outbox_path_into_buf`).
    inbox::outbox_path_into_buf(&worker.name, &worker.dir, outbox_buf);
    // A result of another project or of an earlier run is no news about this
    // worker. The stamp is only worked out for a file that is read at all.
    let stamp = std::cell::OnceCell::new();
    let foreign = |line: &[u8]| {
        stamp
            .get_or_init(|| Stamp::of(root, worker))
            .is_foreign(line)
    };
    let (outbox, outbox_cost) = count(outbox_buf, previous.outbox, Some(&foreign));
    messages::log_path_into_component(workers_dir, &previous.log_component, log_buf);
    let (messages, messages_cost) = count(log_buf, previous.messages, None);
    let mut cost = Cost::default();
    add(&mut cost, outbox_cost);
    add(&mut cost, messages_cost);
    (
        Channels {
            outbox,
            messages,
            seen: previous.seen,
            name: previous.name,
            log_component: previous.log_component,
        },
        cost,
    )
}
