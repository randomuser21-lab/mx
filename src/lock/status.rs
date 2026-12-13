//! `mx lock status`: report holders from the kernel and waiters from tickets.

use std::fs::{self, OpenOptions};
use std::path::Path;

use super::acquire::try_lock;
use super::tickets::{
    age_secs, declared_slots, held_path, pid_alive, slot_path, tickets,
};
use super::{Holder, Status, Waiter};

/// What `mx lock status` reports.
pub(crate) fn status(root: &Path, name: &str) -> Result<Status, String> {
    // A lock nobody took has no directory. Creating it here and reporting
    // `0 token(s)` made a typo indistinguishable from an idle lock, while
    // `feedback path` and `objective show` both refuse a name that does not
    // resolve.
    let dir = super::tickets::lock_dir_path(root, name)?;
    if !dir.is_dir() {
        return Err(format!(
            "no such lock `{}`: nothing has taken it yet (`mx lock acquire {}`)",
            crate::util::display_safe(name, false),
            crate::util::display_safe(name, false)
        ));
    }
    // The recorded capacity is the truth; the largest slot file is only what
    // someone has actually taken, and a lock whose slots are all free has no
    // slot file at all. A lock created before the capacity file existed (or a
    // damaged one) falls back to index + 1, which is exactly the old
    // behaviour.
    let highest_used = fs::read_dir(&dir)
        .ok()
        .map_or(0, |entries| {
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
                .map_or(0, |max| max + 1)
        });
    let slots = declared_slots(&dir).unwrap_or(0).max(highest_used);
    let mut held = Vec::new();
    for slot in 0..slots {
        let path = slot_path(&dir, slot);
        let Ok(file) = OpenOptions::new().read(true).open(&path) else {
            continue;
        };
        // A shared, non-blocking flock fails exactly when someone holds the
        // exclusive one: the only liveness signal that cannot go stale.
        if try_lock(&file, true) {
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
    let waiting = tickets(&dir)?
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
