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
//! * `slots` — the capacity the lock was declared with. A slot file only
//!   exists once someone has actually taken that token, so the largest
//!   `slot-<i>` index is a lower bound on the capacity and never the capacity
//!   itself: a lock declared with `--slots 4` where one holder sits on slot 0
//!   would otherwise report one token. Recorded growth-only, see
//!   [`record_slots`].

use crate::util::{atomic_write, display_safe, project_state_dir};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::parse::slug;

pub(super) fn lock_dir(root: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = lock_dir_path(root, name)?;
    fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            e
        )
    })?;
    Ok(dir)
}

/// Where this lock's directory would be, without creating it. A reader asks
/// the question "does this lock exist" before a writer answers it by mkdir: a
/// status read that created the directory it then reported as empty made a typo
/// read exactly like an idle lock.
pub(super) fn lock_dir_path(root: &Path, name: &str) -> Result<PathBuf, String> {
    let slug = slug(name);
    if slug.is_empty() {
        return Err("lock needs a name".to_string());
    }
    Ok(project_state_dir(root).join("locks").join(&slug))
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
///
/// An unreadable queue is an error, not an empty one: "no tickets" is what
/// makes `acquire` open the FIFO gate and what `status` reports as zero
/// waiters, so swallowing the failure let every waiter enter at once on a lock
/// that simply could not be listed.
pub(super) fn tickets(dir: &Path) -> Result<Vec<(u64, u32, PathBuf)>, String> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| {
        format!(
            "cannot read the wait queue {}: {}",
            display_safe(&dir.display().to_string(), false),
            e
        )
    })?;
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
    Ok(out)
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
    let last = tickets(dir)?.last().map_or(0, |(seq, _, _)| *seq);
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

pub(super) fn slots_path(dir: &Path) -> PathBuf {
    dir.join("slots")
}

/// The capacity recorded by a previous `acquire`, or `None` for a lock made
/// before the file existed (or whose file is unreadable/unparseable — a
/// damaged capacity must not make `status` fail, the slot files still answer).
pub(super) fn declared_slots(dir: &Path) -> Option<usize> {
    let text = fs::read_to_string(slots_path(dir)).ok()?;
    let slots = text.trim().parse::<usize>().ok()?;
    (slots > 0).then_some(slots)
}

/// Record that the lock has at least `slots` tokens.
///
/// Growth only: a caller asking for fewer tokens than the lock already has
/// takes a token of the existing lock, it does not shrink it. Shrinking would
/// strand holders on slots the new capacity no longer covers and would let a
/// second process squeeze a token into a lock a holder believes is saturated.
/// The write is atomic so a concurrent `status` reads either the old or the new
/// number, never a truncated file.
pub(super) fn record_slots(dir: &Path, slots: usize) -> Result<(), String> {
    // The capacity is a read-check-write, and two `mx lock acquire` calls on
    // one lock are exactly the case it is for: without a lock, the process that
    // read the old value last can write the smaller capacity back after the
    // other grew it. The rendezvous is a sidecar, not slot-0: a holder of
    // slot-0 already has its flock, and `flock` is per open file description,
    // so re-opening it here would block on ourselves until the acquire timeout.
    let sidecar = slots_lock_path(dir);
    let guard = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&sidecar)
        .map_err(|e| {
            format!(
                "cannot open {}: {}",
                display_safe(&sidecar.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    crate::registry::lock_file(&guard).map_err(|e| {
        format!(
            "cannot lock {}: {}",
            display_safe(&sidecar.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    if declared_slots(dir).is_some_and(|recorded| recorded >= slots) {
        return Ok(());
    }
    let path = slots_path(dir);
    atomic_write(&path, &format!("{slots}\n")).map_err(|e| {
        format!(
            "cannot record slot capacity in {}: {}",
            display_safe(&path.display().to_string(), false),
            e
        )
    })
}

/// The sidecar that serialises capacity writers (`record_slots`). Never renamed,
/// and distinct from every slot file, so it cannot collide with a holder.
fn slots_lock_path(dir: &Path) -> PathBuf {
    let mut name = slots_path(dir).into_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

pub(super) fn slot_path(dir: &Path, slot: usize) -> PathBuf {
    dir.join(format!("slot-{slot}.lock"))
}

pub(super) fn held_path(dir: &Path, slot: usize) -> PathBuf {
    dir.join(format!("held-{slot}"))
}
