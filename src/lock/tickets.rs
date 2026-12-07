//! On-disk layout and wait-queue bookkeeping for `mx lock`.
//!
//! The lock is a directory of `flock`ed files under `.mx/locks/<name>/`:
//!
//! * `slot-<i>.lock` — one per token. Holding the lock is holding `flock` on
//!   an unused slot, so a holder that dies releases it in the kernel and no
//!   reaper has to run. That is the whole reason this is not a JSON file with
//!   a TTL: a lease can be handed to two holders at once, a `flock` cannot.
//! * `ticket-<seq>-<pid>` — the wait queue. A waiter only tries the slots when
//!   its ticket is the oldest live one, which is what makes the queue FIFO
//!   without a writer to serialise it. A ticket whose pid is gone is reaped by
//!   whoever notices, so a crashed waiter cannot block the queue.
//! * `held-<slot>` — presentation only (`<owner> <pid>`), rewritten on every
//!   acquisition. `status` trusts the kernel, not this file.

use crate::util::{display_safe, project_state_dir};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::parse::slug;

pub(super) fn lock_dir(root: &Path, name: &str) -> Result<PathBuf, String> {
    let slug = slug(name);
    if slug.is_empty() {
        return Err("lock needs a name".to_string());
    }
    let dir = project_state_dir(root).join("locks").join(&slug);
    fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            e
        )
    })?;
    Ok(dir)
}

pub(super) fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // A zombie still has a /proc entry but is not running; treating it as alive
    // would strand a ticket forever.
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat.split_whitespace().nth(2).is_none_or(|s| s != "Z"),
        Err(_) => false,
    }
}

pub(super) fn age_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map_or(0, |d| d.as_secs())
}

/// Every ticket, oldest first.
pub(super) fn tickets(dir: &Path) -> Vec<(u64, u32, PathBuf)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let Some(rest) = entry
            .file_name()
            .to_string_lossy()
            .strip_prefix("ticket-")
            .map(str::to_string)
        else {
            continue;
        };
        let mut parts = rest.split('-');
        let (Some(seq), Some(pid)) = (parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(seq), Ok(pid)) = (seq.parse::<u64>(), pid.parse::<u32>()) {
            out.push((seq, pid, entry.path()));
        }
    }
    out.sort_by_key(|(seq, _, _)| *seq);
    out
}

/// A ticket whose owner's pid is alive but which has not been touched in this
/// long is treated as stale. A recycled pid would otherwise keep a dead
/// waiter's ticket looking live and block the queue forever; a live waiter
/// refreshes its ticket (see `acquire`), so it never reaches this age.
const TICKET_TTL: Duration = Duration::from_mins(15);

/// Drop tickets whose owner is gone or whose age exceeds `TICKET_TTL`, in
/// place. Without this a waiter killed by the user (or whose pid was recycled)
/// would keep the queue waiting for a process that will never take a slot.
/// Survivors stay in `tickets`, oldest first.
pub(super) fn reap_tickets(tickets: &mut Vec<(u64, u32, PathBuf)>) {
    tickets.retain(|(_, pid, path)| {
        if pid_alive(*pid) && age_secs(path) < TICKET_TTL.as_secs() {
            true
        } else {
            let _ = fs::remove_file(path);
            false
        }
    });
}

/// Claim a sequence and create our ticket atomically. `create_new` (`O_EXCL`)
/// lets exactly one of two waiters that listed the same last sequence win, so
/// the loser moves to the next number instead of sharing a sequence and
/// breaking FIFO. A write failure is returned, not swallowed: a caller that
/// cannot create its ticket never joins the queue and must fail the acquire.
pub(super) fn create_ticket(dir: &Path, pid: u32) -> Result<(u64, PathBuf), String> {
    let last = tickets(dir).last().map_or(0, |(seq, _, _)| *seq);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64);
    let mut seq = now.max(last + 1);
    loop {
        let path = dir.join(format!("ticket-{seq}-{pid}"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok((seq, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => seq += 1,
            Err(e) => {
                return Err(format!(
                    "cannot create ticket in {}: {}",
                    display_safe(&dir.display().to_string(), false),
                    e
                ))
            }
        }
    }
}

pub(super) fn slot_path(dir: &Path, slot: usize) -> PathBuf {
    dir.join(format!("slot-{slot}.lock"))
}

pub(super) fn held_path(dir: &Path, slot: usize) -> PathBuf {
    dir.join(format!("held-{slot}"))
}
