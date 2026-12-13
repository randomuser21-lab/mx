//! Taking a token: the `flock` loop, the FIFO ticket gate and reentrance.

use crate::util::display_safe;
use std::fs::{self, File, OpenOptions};
use std::path::Path;
use std::time::{Duration, Instant};

use super::tickets::{
    create_ticket, declared_slots, held_path, lock_dir, reap_tickets, record_slots, slot_path,
    tickets,
};
use super::{Token, HELD};

#[cfg(unix)]
pub(crate) fn try_lock(file: &File, shared: bool) -> bool {
    use std::os::unix::io::AsRawFd;
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_SH: i32 = 1;
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    let op = if shared { LOCK_SH } else { LOCK_EX } | LOCK_NB;
    unsafe { flock(file.as_raw_fd(), op) == 0 }
}

// The whole lock is built on `flock` and `/proc`, so a non-unix target cannot
// provide mutual exclusion.`acquire` refuses such a target before it ever gets
// here (the guard at the top of it), so this only has to exist and keep the
// `bool` signature its callers use: it must never answer `true`, which would
// silently hand the same slot to every caller.
#[cfg(not(unix))]
pub(crate) fn try_lock(_file: &File, _shared: bool) -> bool {
    false
}

/// Take one token of `name`, waiting up to `wait` for a free slot.
///
/// `slots` is how many tokens the lock has; asking for more than an existing
/// lock is the normal way to grow it. The returned token must be kept alive for
/// as long as the caller is inside the critical section.
pub(crate) fn acquire(
    root: &Path,
    name: &str,
    slots: usize,
    wait: Option<Duration>,
    owner: &str,
) -> Result<Token, String> {
    let dir = lock_dir(root, name)?;
    if slots == 0 {
        return Err("--slots needs at least one token".to_string());
    }
    // Every slot is a `flock` plus a `/proc` liveness read, so a non-unix
    // target cannot provide mutual exclusion at all. Refuse it here, loudly,
    // instead of letting `try_lock` answer for slots it cannot judge.
    #[cfg(not(unix))]
    return Err("mx lock requires a unix target (flock)".to_string());
    // Declare the capacity before anything can fail: it belongs to the lock,
    // not to this attempt, so a caller that times out (or a waiter still
    // queued) must not leave `status` under-reporting the tokens the lock
    // really offers.
    record_slots(&dir, slots)?;
    // Probe the lock's whole capacity, not the number this caller asked for: a
    // process asking for `--slots 1` of a four-token lock must be able to take
    // any free token, and scanning `0..1` made it wait on a slot held by
    // somebody else while three sat free.
    let capacity = declared_slots(&dir).unwrap_or(slots).max(slots);
    let pid = std::process::id();
    // Canonicalise so two spellings of the same directory share one depth entry;
    // otherwise a nested call would not recognise the slot it already holds.
    let key = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    let held = HELD.with(|h| h.borrow().get(&key).cloned().unwrap_or_default());
    // Reentrant: this thread already holds every slot, so re-acquiring would
    // self-deadlock on our own descriptor. Return a token that shares the outer
    // one; its Drop only decrements the depth.
    if !held.is_empty() && (0..capacity).all(|slot| held.contains(&slot)) {
        let slot = held[0];
        HELD.with(|h| h.borrow_mut().entry(key.clone()).or_default().push(slot));
        return Ok(Token {
            slot,
            pid,
            seq: 0,
            _file: None,
            key: Some(key),
        });
    }
    let (seq, ticket) = create_ticket(&dir, pid)?;
    let started = Instant::now();
    let mut last_touch = Instant::now();
    let token = loop {
        // Keep our ticket fresh so the TTL reaper never mistakes a live waiter
        // for a recycled pid. Throttled to ~1s; the ticket is only touched while
        // we are still waiting.
        if last_touch.elapsed() >= Duration::from_secs(1) {
            // A ticket that cannot be refreshed is reaped after `TICKET_TTL`,
            // and a reaped waiter can never be the queue head again: the wait
            // would hang forever with no message. Fail the acquire instead and
            // leave the queue without our entry.
            if let Err(e) = fs::write(&ticket, b"") {
                let _ = fs::remove_file(&ticket);
                return Err(format!(
                    "cannot keep the wait ticket {} fresh: {e}",
                    display_safe(&ticket.display().to_string(), false)
                ));
            }
            last_touch = Instant::now();
        }
        // One listing per tick: reap the dead, then reuse the survivors for the
        // head instead of a second read_dir.
        let mut live = tickets(&dir)?;
        reap_tickets(&mut live);
        // FIFO: only the oldest live ticket may try the slots.
        let oldest = live.first().map(|(seq, _, _)| *seq);
        let mut taken = None;
        if oldest.is_none_or(|head| head == seq) {
            for slot in 0..capacity {
                // A slot this thread already holds is ours; do not re-`flock` it.
                if held.contains(&slot) {
                    continue;
                }
                let path = slot_path(&dir, slot);
                let Ok(file) = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&path)
                else {
                    continue;
                };
                if !try_lock(&file, false) {
                    continue;
                }
                HELD.with(|h| h.borrow_mut().entry(key.clone()).or_default().push(slot));
                // Presentation only; `status` reads the kernel, not this. An
                // empty owner must not leave a leading space, or `status` would
                // read the pid as the owner and report pid 0.
                let owner = owner.trim();
                let text = if owner.is_empty() {
                    format!("{pid}\n")
                } else {
                    format!("{owner} {pid}\n")
                };
                let _ = fs::write(held_path(&dir, slot), text);
                taken = Some(Token {
                    slot,
                    pid,
                    seq,
                    _file: Some(file),
                    key: Some(key.clone()),
                });
                break;
            }
        }
        if let Some(token) = taken {
            break token;
        }
        if let Some(wait) = wait {
            if started.elapsed() >= wait {
                let waiting = live.len();
                let _ = fs::remove_file(&ticket);
                // Report the lock's capacity, not this caller's `--slots`: a
                // process asking for 1 token of a 4-token lock used to be told
                // the lock had one token, which reads as a bug in the lock
                // rather than as contention on a bigger one.
                let capacity = declared_slots(&dir).unwrap_or(slots);
                return Err(format!(
                    "timed out after {}s waiting for `{}` ({} token(s), {} waiting)",
                    wait.as_secs(),
                    display_safe(name, false),
                    capacity,
                    waiting
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let _ = fs::remove_file(&ticket);
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::status;
    use std::path::PathBuf;

    fn root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mx-lock-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_second_token_waits_for_the_first_to_be_released() {
        let root = root("slots");
        let first = acquire(&root, "build", 1, None, "one").unwrap();
        assert_eq!(first.slot, 0);

        let waiter_root = root.clone();
        let waiter = std::thread::spawn(move || {
            acquire(
                &waiter_root,
                "build",
                1,
                Some(Duration::from_secs(5)),
                "two",
            )
        });
        std::thread::sleep(Duration::from_millis(150));
        assert!(!waiter.is_finished(), "the second token must wait");
        drop(first);
        let second = waiter.join().unwrap().unwrap();
        assert_eq!(second.slot, 0);
        drop(second);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn two_slots_let_two_holders_in() {
        let root = root("two");
        let a = acquire(&root, "gpu", 2, None, "a").unwrap();
        let b = acquire(&root, "gpu", 2, None, "b").unwrap();
        assert_ne!(a.slot, b.slot);
        let status = status(&root, "gpu").unwrap();
        assert_eq!(status.slots, 2);
        assert_eq!(status.held.len(), 2);
        drop(a);
        drop(b);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn acquire_records_the_declared_capacity_even_when_one_slot_is_taken() {
        let root = root("capacity");
        let token = acquire(&root, "wide", 4, None, "one").unwrap();
        assert_eq!(token.slot, 0);
        let status = status(&root, "wide").unwrap();
        // One slot file exists, but the lock was declared with four tokens.
        assert_eq!(status.slots, 4);
        assert_eq!(status.held.len(), 1);
        drop(token);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_smaller_slots_does_not_shrink_a_grown_lock() {
        let root = root("capacity-grow");
        let first = acquire(&root, "wide", 4, None, "one").unwrap();
        // Asking for fewer tokens than the lock has takes a token of the
        // existing lock; it must never rewrite the capacity down.
        let second = acquire(&root, "wide", 2, None, "two").unwrap();
        assert_eq!(status(&root, "wide").unwrap().slots, 4);
        drop(second);
        drop(first);
        let grown = acquire(&root, "wide", 8, None, "three").unwrap();
        assert_eq!(status(&root, "wide").unwrap().slots, 8);
        drop(grown);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_lock_without_a_capacity_file_reports_the_highest_slot_index() {
        let root = root("legacy");
        let dir = lock_dir(&root, "legacy").unwrap();
        // The state a lock made before the capacity file leaves behind: two
        // slot files, no `slots`.
        fs::write(slot_path(&dir, 0), b"").unwrap();
        fs::write(slot_path(&dir, 1), b"").unwrap();
        assert_eq!(status(&root, "legacy").unwrap().slots, 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_timeout_names_the_locks_real_capacity_not_the_ask() {
        let root = root("capacity-timeout");
        // Occupy every token of the three-token lock: one call takes one token,
        // and the slots are distinct until this thread holds them all.
        let one = acquire(&root, "busy", 3, None, "one").unwrap();
        let two = acquire(&root, "busy", 3, None, "two").unwrap();
        let three = acquire(&root, "busy", 3, None, "three").unwrap();
        // This thread already holds a slot of `busy`, so the reentrant path
        // would answer it; a fresh thread waits instead and times out.
        let waiter_root = root.clone();
        let err = std::thread::spawn(move || {
            acquire(
                &waiter_root,
                "busy",
                1,
                Some(Duration::from_millis(80)),
                "two",
            )
        })
        .join()
        .unwrap()
        .err()
        .expect("a lock with every slot taken must time out");
        assert!(err.contains("3 token(s)"), "{err}");
        drop((one, two, three));
        let _ = fs::remove_dir_all(&root);
    }

    /// Asking for fewer tokens than the lock has takes a token of the existing
    /// lock (`tickets::record_slots`), so it must probe the lock's capacity and
    /// not the caller's number: probing `0..1` on a three-token lock made a
    /// caller wait on slot 0 while slots 1 and 2 sat free.
    #[test]
    fn asking_for_fewer_tokens_takes_a_free_one_of_the_bigger_lock() {
        let root = root("capacity-fewer");
        let held = acquire(&root, "wide", 3, None, "one").unwrap();
        let waiter_root = root.clone();
        let token = std::thread::spawn(move || {
            acquire(
                &waiter_root,
                "wide",
                1,
                Some(Duration::from_secs(2)),
                "two",
            )
        })
        .join()
        .unwrap()
        .expect("a free token of the existing lock must be taken, not waited on");
        assert_ne!(token.slot, held.slot, "two holders cannot share one slot");
        drop(token);
        drop(held);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_ticket_from_a_dead_waiter_stops_blocking_the_queue() {
        let root = root("reap");
        let dir = lock_dir(&root, "reap").unwrap();
        // A ticket whose pid cannot exist: the queue must not wait for it.
        fs::write(dir.join("ticket-1-4000000"), b"").unwrap();
        let token = acquire(&root, "reap", 1, Some(Duration::from_secs(2)), "live").unwrap();
        assert_eq!(token.slot, 0);
        assert!(!dir.join("ticket-1-4000000").exists());
        drop(token);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reacquiring_a_full_lock_is_reentrant_not_a_self_deadlock() {
        let root = root("reentrant");
        let outer = acquire(&root, "solo", 1, None, "one").unwrap();
        assert_eq!(outer.slot, 0);

        // A second acquire on the same thread must not deadlock on our own
        // descriptor; it shares the outer token instead. `wait` is `None` on
        // purpose: the reentrant path returns before it ever consults the
        // timeout, so a regression here hangs (a clear failure) instead of
        // silently passing after a wall-clock wait. No timing to flake on.
        let inner = acquire(&root, "solo", 1, None, "one").unwrap();
        assert_eq!(inner.slot, 0);

        // Dropping the inner guard must not free the slot the outer still holds.
        drop(inner);
        assert_eq!(status(&root, "solo").unwrap().held.len(), 1);
        drop(outer);
        assert_eq!(status(&root, "solo").unwrap().held.len(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_empty_owner_still_reports_the_pid() {
        let root = root("empty-owner");
        let token = acquire(&root, "anon", 1, None, "").unwrap();
        let status = status(&root, "anon").unwrap();
        assert_eq!(status.held.len(), 1);
        assert_eq!(status.held[0].owner, "");
        assert_eq!(status.held[0].pid, std::process::id());
        drop(token);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_wait_that_expires_names_the_lock() {
        let root = root("timeout");
        let held = acquire(&root, "busy", 1, None, "one").unwrap();
        // A different thread does not share our reentrance depth, so it must
        // wait and time out rather than re-enter our token.
        let waiter_root = root.clone();
        let waiter = std::thread::spawn(move || {
            acquire(
                &waiter_root,
                "busy",
                1,
                Some(Duration::from_millis(80)),
                "two",
            )
        });
        let err = waiter
            .join()
            .unwrap()
            .err()
            .expect("a full lock must time out");
        assert!(err.contains("timed out"), "{err}");
        assert!(err.contains("busy"), "{err}");
        drop(held);
        let _ = fs::remove_dir_all(&root);
    }
}
