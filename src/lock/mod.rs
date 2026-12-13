//! `mx lock`: a named, N-token advisory lock with a FIFO wait queue.
//!
//! The lock is a directory of `flock`ed files under `.mx/locks/<name>/` (see
//! [`tickets`] for the on-disk layout). Scope is the project, like every other
//! mx state: two projects do not share a lock, because they do not share a
//! root. A lock that must be global to the machine belongs in the resource
//! itself (a lock file, a port, a database).
//!
//! A token lives as long as the process that took it: `mx lock acquire` parks
//! until it is killed, until `--ttl` expires, or until the command after `--`
//! finishes. `release` is the cleanup form: only the kernel can hand a live
//! slot back, so releasing a token whose owner is still running is refused, and
//! releasing one whose owner is gone clears the queue entry and the presentation
//! file that owner could not remove itself.

mod acquire;
mod parse;
mod release;
mod status;
mod tickets;

pub(crate) use acquire::acquire;
pub(crate) use parse::parse_duration;
pub(crate) use release::{hold, release};
pub(crate) use status::status;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;

/// A held token. The `File` is what keeps the slot locked: dropping it (or the
/// process exiting) is the release.
pub(crate) struct Token {
    pub slot: usize,
    pub pid: u32,
    pub seq: u64,
    /// Kept for its Drop: closing the descriptor is what releases the slot.
    /// `None` for a reentrant token, whose slot is still owned by the outer
    /// guard's descriptor.
    pub(crate) _file: Option<File>,
    /// Which lock this token belongs to, so Drop decrements the right depth
    /// entry.
    pub(crate) key: Option<PathBuf>,
}

// The same thread can take a token it already holds (a nested critical
// section). A second `flock` on another descriptor of our own slot would block
// forever with no timeout, so the slots this thread holds are counted here and
// a re-acquisition returns a token that shares the outer descriptor. Other
// threads and processes still serialise on the real `flock`.
thread_local! {
    pub(crate) static HELD: RefCell<HashMap<PathBuf, Vec<usize>>> =
        RefCell::new(HashMap::new());
}

impl Drop for Token {
    fn drop(&mut self) {
        // Pop this acquisition off the thread's held-slot stack. Only the
        // outermost guard for a slot owns a descriptor; the reentrant ones just
        // decrement the depth, so the slot is released once, by the guard that
        // took it.
        // Remove *this* slot, not the top of the stack: a thread holding slot 0
        // and slot 1 that drops the token of slot 0 first would otherwise pop
        // the entry for slot 1 and believe a slot it still flocks is free.
        if let Some(key) = self.key.take() {
            HELD.with(|held| {
                let mut held = held.borrow_mut();
                if let Some(stack) = held.get_mut(&key) {
                    if let Some(at) = stack.iter().rposition(|slot| *slot == self.slot) {
                        stack.remove(at);
                    }
                    if stack.is_empty() {
                        held.remove(&key);
                    }
                }
            });
        }
    }
}

impl Token {
    /// The string `mx lock release --token` takes.
    ///
    /// A reentrant token carries `seq` 0: it shares the outer guard's
    /// descriptor, so it has no queue entry and nothing of its own to release.
    pub(crate) fn id(&self) -> String {
        format!("{}-{}-{}", self.slot, self.pid, self.seq)
    }

    pub(crate) fn parse_id(raw: &str) -> Option<(usize, u32, u64)> {
        let mut parts = raw.split('-');
        Some((
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        ))
    }
}

/// One occupied slot as `status` reports it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Holder {
    pub slot: usize,
    pub owner: String,
    pub pid: u32,
    pub age_secs: u64,
}

/// One waiter as `status` reports it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Waiter {
    pub pid: u32,
    pub seq: u64,
    pub age_secs: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub name: String,
    pub slots: usize,
    pub held: Vec<Holder>,
    pub waiting: Vec<Waiter>,
}
