//! The names of a team whose members are not all started yet.
//!
//! A member gets its record when its turn comes, which behind a budget can be
//! an hour after the team was checked. A record written earlier would look like
//! a dead worker, and `restore` would launch it. So the names wait in a file
//! that counts only while its owner holds its lock: a crash frees them.

use std::fs;
use std::io::{Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn reserved_dir(root: &Path) -> PathBuf {
    crate::util::project_state_dir(root).join("reserved")
}

/// The session names that other teams reserve. The caller holds the registry
/// lock, so that a check and what it allows are one step.
pub(crate) fn reserved_sessions(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(reserved_dir(root)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            // What is still there afterwards has a live owner.
            crate::util::remove_idle_lock(&entry.path());
            fs::read_to_string(entry.path())
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The reservation of one team. A session name stands for the worker name it is
/// derived from. Dropping it frees what is left.
pub(crate) struct Reservation {
    path: PathBuf,
    file: fs::File,
    /// In launch order.
    sessions: Vec<String>,
}

impl Reservation {
    /// Reserve `sessions`. The caller holds the registry lock and has checked
    /// them against the records and [`reserved_sessions`].
    pub(crate) fn new(root: &Path, sessions: Vec<String>) -> Result<Reservation, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = reserved_dir(root);
        let number = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{}-{number}", std::process::id()));
        let reserve = || {
            crate::util::ensure_dir(&dir)?;
            let mut reservation = Reservation {
                file: crate::util::lock_path(&path)?,
                path: path.clone(),
                sessions,
            };
            reservation.write()?;
            Ok(reservation)
        };
        reserve().map_err(|e: std::io::Error| {
            format!(
                "cannot reserve the names of the team: {}",
                crate::util::display_safe(&e.to_string(), false)
            )
        })
    }

    /// The next `count` sessions have their record, or failed: a name that its
    /// worker gives up from now on is free again.
    pub(crate) fn release(&mut self, root: &Path, count: usize) {
        self.sessions.drain(..count.min(self.sessions.len()));
        // Without the lock a reader could see half of the list. Names that stay
        // reserved for too long are the lesser harm.
        if let Ok(_lock) = crate::registry::lock(root) {
            let _ = self.write();
        }
    }

    fn write(&mut self) -> std::io::Result<()> {
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.file.write_all(self.sessions.join("\n").as_bytes())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reservation_lasts_as_long_as_its_owner() {
        let root = crate::util::TempRoot::new("reserve");
        let names = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert!(reserved_sessions(&root).is_empty());
        let mut team = Reservation::new(&root, names(&["mx-a", "mx-b", "mx-c"])).unwrap();
        assert_eq!(reserved_sessions(&root), ["mx-a", "mx-b", "mx-c"]);
        team.release(&root, 2);
        assert_eq!(reserved_sessions(&root), ["mx-c"]);
        drop(team);
        assert!(reserved_sessions(&root).is_empty());
        // What a crash leaves behind: the file, and nobody who holds its lock.
        let left = reserved_dir(&root).join("1-0");
        fs::write(&left, "mx-a").unwrap();
        assert!(reserved_sessions(&root).is_empty());
        assert!(!left.exists());
    }
}
