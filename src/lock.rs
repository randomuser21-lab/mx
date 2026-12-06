//! `mx lock`: a named, N-token advisory lock with a FIFO wait queue.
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
//!
//! Scope is the project, like every other mx state: two projects do not share
//! a lock, because they do not share a root. A lock that must be global to the
//! machine belongs in the resource itself (a lock file, a port, a database).
//!
//! A token lives as long as the process that took it: `mx lock acquire` parks
//! until it is killed, until `--ttl` expires, or until the command after `--`
//! finishes. `release` is the explicit form, for a caller that holds the token
//! in the same process.

use crate::util::{display_safe, fnv1a, project_state_dir};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A held token. The `File` is what keeps the slot locked: dropping it (or the
/// process exiting) is the release.
pub struct Token {
    pub slot: usize,
    pub pid: u32,
    pub seq: u64,
    /// Kept for its Drop: closing the descriptor is what releases the slot.
    /// `None` for a reentrant token, whose slot is still owned by the outer
    /// guard's descriptor.
    _file: Option<File>,
    /// Which lock this token belongs to, so Drop decrements the right depth
    /// entry.
    key: Option<PathBuf>,
}

// The same thread can take a token it already holds (a nested critical
// section). A second `flock` on another descriptor of our own slot would block
// forever with no timeout, so the slots this thread holds are counted here and
// a re-acquisition returns a token that shares the outer descriptor. Other
// threads and processes still serialise on the real `flock`.
thread_local! {
    static HELD: RefCell<HashMap<PathBuf, Vec<usize>>> = RefCell::new(HashMap::new());
}

impl Drop for Token {
    fn drop(&mut self) {
        // Pop this acquisition off the thread's held-slot stack. Only the
        // outermost guard for a slot owns a descriptor; the reentrant ones just
        // decrement the depth, so the slot is released once, by the guard that
        // took it.
        if let Some(key) = self.key.take() {
            HELD.with(|held| {
                let mut held = held.borrow_mut();
                if let Some(stack) = held.get_mut(&key) {
                    stack.pop();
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
    pub fn id(&self) -> String {
        format!("{}-{}-{}", self.slot, self.pid, self.seq)
    }

    fn parse_id(raw: &str) -> Option<(usize, u32, u64)> {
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
pub struct Holder {
    pub slot: usize,
    pub owner: String,
    pub pid: u32,
    pub age_secs: u64,
}

/// One waiter as `status` reports it.
#[derive(Debug, PartialEq, Eq)]
pub struct Waiter {
    pub pid: u32,
    pub seq: u64,
    pub age_secs: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub name: String,
    pub slots: usize,
    pub held: Vec<Holder>,
    pub waiting: Vec<Waiter>,
}

/// `15m`, `30s`, `500ms` or a bare number of seconds.
pub fn parse_duration(raw: &str) -> Option<Duration> {
    let raw = raw.trim();
    let digits = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    if digits == 0 {
        return None;
    }
    let value: u64 = raw[..digits].parse().ok()?;
    let secs = match raw[digits..].trim() {
        "" | "s" | "sec" | "secs" | "second" | "seconds" => value,
        "m" | "min" | "mins" | "minute" | "minutes" => value * 60,
        "h" | "hour" | "hours" => value * 3600,
        "ms" | "milli" | "millis" | "millisecond" | "milliseconds" => {
            return Some(Duration::from_millis(value))
        }
        _ => return None,
    };
    Some(Duration::from_secs(secs))
}

fn lock_dir(root: &Path, name: &str) -> Result<PathBuf, String> {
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

/// A filesystem-safe spelling of a lock name: two names that differ only by
/// punctuation must not share a directory.
fn slug(name: &str) -> String {
    let slug = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    // The fold is lossy (case, punctuation), so two distinct names can map to
    // the same slug and share a lock. Keep the empty guard for lock_dir, and
    // disambiguate a lossy fold with a short hash of the original, the same
    // way registry::file_stem does.
    if slug.is_empty() || slug == name {
        return slug;
    }
    format!("{}-{:016x}", slug, fnv1a(name))
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // A zombie still has a /proc entry but is not running; treating it as alive
    // would strand a ticket forever.
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat.split_whitespace().nth(2).is_some_and(|s| s == "Z"),
        Err(_) => false,
    }
}

fn age_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Every ticket, oldest first.
fn tickets(dir: &Path) -> Vec<(u64, u32, PathBuf)> {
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
const TICKET_TTL: Duration = Duration::from_secs(900);

/// Drop tickets whose owner is gone or whose age exceeds `TICKET_TTL`, in
/// place. Without this a waiter killed by the user (or whose pid was recycled)
/// would keep the queue waiting for a process that will never take a slot.
/// Survivors stay in `tickets`, oldest first.
fn reap_tickets(tickets: &mut Vec<(u64, u32, PathBuf)>) {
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
fn create_ticket(dir: &Path, pid: u32) -> Result<(u64, PathBuf), String> {
    let last = tickets(dir).last().map(|(seq, _, _)| *seq).unwrap_or(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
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

fn slot_path(dir: &Path, slot: usize) -> PathBuf {
    dir.join(format!("slot-{slot}.lock"))
}

fn held_path(dir: &Path, slot: usize) -> PathBuf {
    dir.join(format!("held-{slot}"))
}

#[cfg(unix)]
fn try_lock(file: &File, shared: bool) -> Result<bool, String> {
    use std::os::unix::io::AsRawFd;
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_SH: i32 = 1;
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    let op = if shared { LOCK_SH } else { LOCK_EX } | LOCK_NB;
    Ok(unsafe { flock(file.as_raw_fd(), op) == 0 })
}

// The whole lock is built on `flock` and `/proc`, so a non-unix target cannot
// provide mutual exclusion. Fail loudly instead of returning `true`, which
// would silently hand the same slot to every caller.
#[cfg(not(unix))]
fn try_lock(_file: &File, _shared: bool) -> Result<bool, String> {
    Err("mx lock requires a unix target (flock)".to_string())
}

/// Take one token of `name`, waiting up to `wait` for a free slot.
///
/// `slots` is how many tokens the lock has; asking for more than an existing
/// lock is the normal way to grow it. The returned token must be kept alive for
/// as long as the caller is inside the critical section.
pub fn acquire(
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
    let pid = std::process::id();
    // Canonicalise so two spellings of the same directory share one depth entry;
    // otherwise a nested call would not recognise the slot it already holds.
    let key = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    let held = HELD.with(|h| h.borrow().get(&key).cloned().unwrap_or_default());
    // Reentrant: this thread already holds every slot, so re-acquiring would
    // self-deadlock on our own descriptor. Return a token that shares the outer
    // one; its Drop only decrements the depth.
    if !held.is_empty() && (0..slots).all(|slot| held.contains(&slot)) {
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
            let _ = fs::write(&ticket, b"");
            last_touch = Instant::now();
        }
        // One listing per tick: reap the dead, then reuse the survivors for the
        // head instead of a second read_dir.
        let mut live = tickets(&dir);
        reap_tickets(&mut live);
        // FIFO: only the oldest live ticket may try the slots.
        let head = live.first().map(|(seq, _, _)| *seq);
        let mut taken = None;
        if head.is_none_or(|head| head == seq) {
            for slot in 0..slots {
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
                if !try_lock(&file, false)? {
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
                return Err(format!(
                    "timed out after {}s waiting for `{}` ({} token(s), {} waiting)",
                    wait.as_secs(),
                    display_safe(name, false),
                    slots,
                    waiting
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let _ = fs::remove_file(&ticket);
    Ok(token)
}

/// Release a token. Idempotent: a second release is not an error, because a
/// retry or a `Drop` after an explicit release is normal.
pub fn release(root: &Path, name: &str, id: String) -> Result<(), String> {
    let dir = lock_dir(root, name)?;
    let Some((slot, pid, seq)) = Token::parse_id(&id) else {
        return Err(format!("invalid token `{}`", display_safe(&id, false)));
    };
    if pid != std::process::id() && pid_alive(pid) {
        return Err(format!(
            "token `{}` is held by pid {}, which is still running; only the holder releases it",
            display_safe(&id, false),
            pid
        ));
    }
    let _ = fs::remove_file(dir.join(format!("ticket-{seq}-{pid}")));
    let _ = fs::remove_file(held_path(&dir, slot));
    println!("released {} (slot {})", display_safe(&id, false), slot);
    Ok(())
}

/// Park the current thread until `ttl` passes, then drop the token. This is
/// the holder side of `--ttl`: nothing can hand the slot to a second process
/// while this one is still inside the critical section, so the holder is the
/// only one that may decide it has held it long enough.
pub fn hold(token: Token, ttl: Duration) {
    std::thread::sleep(ttl);
    drop(token);
}

/// What `mx lock status` reports.
pub fn status(root: &Path, name: &str) -> Result<Status, String> {
    let dir = lock_dir(root, name)?;
    let slots = fs::read_dir(&dir)
        .ok()
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .strip_prefix("slot-")
                        .and_then(|s| s.strip_suffix(".lock"))
                        .and_then(|s| s.parse::<usize>().ok())
                })
                .max()
                .map(|max| max + 1)
                .unwrap_or(0)
        })
        .unwrap_or(0);
    let mut held = Vec::new();
    for slot in 0..slots {
        let path = slot_path(&dir, slot);
        let Ok(file) = OpenOptions::new().read(true).open(&path) else {
            continue;
        };
        // A shared, non-blocking flock fails exactly when someone holds the
        // exclusive one: the only liveness signal that cannot go stale.
        if try_lock(&file, true)? {
            continue;
        }
        let text = fs::read_to_string(held_path(&dir, slot)).unwrap_or_default();
        // The pid is always the last field; the owner is whatever precedes it.
        // Reading from the end keeps an empty owner empty instead of letting the
        // pid be mistaken for the owner (which `split_whitespace` would do).
        let mut parts = text.split_whitespace();
        let pid = parts.next_back().and_then(|p| p.parse().ok()).unwrap_or(0);
        let owner = parts.next_back().unwrap_or("").to_string();
        held.push(Holder {
            slot,
            owner,
            pid,
            age_secs: age_secs(&path),
        });
    }
    let waiting = tickets(&dir)
        .into_iter()
        .filter(|(_, pid, _)| pid_alive(*pid))
        .map(|(seq, pid, path)| Waiter {
            pid,
            seq,
            age_secs: age_secs(&path),
        })
        .collect();
    Ok(Status {
        name: name.to_string(),
        slots,
        held,
        waiting,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mx-lock-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn durations_parse_in_every_spelling() {
        assert_eq!(parse_duration("30"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("15m"), Some(Duration::from_secs(900)));
        assert_eq!(parse_duration("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("soon"), None);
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
        // descriptor; it shares the outer token instead.
        let inner =
            acquire(&root, "solo", 1, Some(Duration::from_secs(2)), "one").unwrap();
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
