//! The per-worker memo and the scan pass that drives it.
//!
//! A [`Counter`] remembers the last count per worker so a pass reads only what
//! is new; entries for vanished workers are evicted in the same pass.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::inbox;
use crate::messages;
use crate::registry::Worker;

use super::count::count;
use super::{Cost, Feed};

#[derive(Clone, Copy, Default)]
pub(super) struct Counted {
    pub(super) bytes: u64,
    pub(super) lines: u64,
    /// Identity of the file these counts came from (`(dev, ino)`), or `None`
    /// when there was no file. A reused worker name in a different `dir` points
    /// at a different outbox; a differing identity forces a recount instead of
    /// resuming the old file's byte offset in the new one.
    pub(super) id: Option<(u64, u64)>,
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
}

/// Remembers the last count per worker so a pass reads only what is new.
#[derive(Default)]
pub struct Counter {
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
    pub fn cost(&self) -> Cost {
        self.cost
    }

    /// Bytes read from channel files so far. Only the tests read it.
    #[cfg(test)]
    pub fn read_bytes(&self) -> u64 {
        self.read
    }

    /// Count both channels of every worker. Entries for workers that are no
    /// longer listed are dropped in the same pass, so the memo stays the size
    /// of the registry rather than its history.
    pub fn scan(&mut self, root: &Path, workers: &[Worker]) -> Vec<Feed> {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let mut feed = Vec::with_capacity(workers.len());
        let mut cost = Cost::default();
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
                let before = slot.outbox.lines + slot.messages.lines;
                let (channels, channel_cost) = scan_one(root, worker, slot.clone());
                add(&mut cost, channel_cost);
                label = Arc::clone(&channels.name);
                lines = channels.outbox.lines + channels.messages.lines;
                grew = lines > before;
                *slot = Channels {
                    seen: generation,
                    ..channels
                };
            } else {
                let (channels, channel_cost) = scan_one(root, worker, Channels::default());
                add(&mut cost, channel_cost);
                lines = channels.outbox.lines + channels.messages.lines;
                grew = lines > 0;
                label = Arc::from(name);
                self.counted.insert(
                    Arc::clone(&label),
                    Channels {
                        seen: generation,
                        name: Arc::clone(&label),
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
fn scan_one(root: &Path, worker: &Worker, previous: Channels) -> (Channels, Cost) {
    // Borrow the worker's name for the outbox path instead of allocating a
    // component `String` per worker per pass (see `inbox::outbox_path_into`).
    let (outbox, outbox_cost) =
        count(&inbox::outbox_path_into(&worker.name, &worker.dir), previous.outbox);
    let (messages, messages_cost) =
        count(&messages::log_path(root, &worker.name), previous.messages);
    let mut cost = Cost::default();
    add(&mut cost, outbox_cost);
    add(&mut cost, messages_cost);
    (
        Channels {
            outbox,
            messages,
            seen: previous.seen,
            name: previous.name,
        },
        cost,
    )
}