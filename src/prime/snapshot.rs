//! Durable session rows and the in-memory roster snapshot.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::registry::Worker;

use super::run_child::canonical;
use super::status::status_for_row;
use super::status::PrimeStatus;

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub session_id: String,
    pub session_file: PathBuf,
    pub active_session_id: Option<String>,
    pub lifecycle: String,
    pub activity: String,
    pub is_streaming: bool,
    pub attached_clients: u64,
    pub created: Option<String>,
    /// True for a row returned by `sessions --json`, which is a resident
    /// daemon worker. `list --all --json` also includes saved/archived rows.
    pub resident: bool,
    /// `session_file` canonicalized once at parse time. Identity matching and
    /// roster merging compare this instead of re-running `canonicalize` (two
    /// syscalls) for every resident x catalog pair on every load.
    pub session_file_canon: PathBuf,
    /// `cwd` canonicalized once at parse time so discovery does not canonicalize
    /// the same row directory on every spawn poll.
    pub cwd_canon: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub rows: Vec<SessionRow>,
    /// Set when one of the roster commands failed. Callers keep the tmux
    /// status instead of inventing a Prime status from an empty snapshot.
    pub error: Option<String>,
    /// True when `sessions --json` was read successfully. `kill` only needs
    /// this half of the roster (resident routing ids), so a failing catalog
    /// command must not block a stop.
    pub resident_ready: bool,
    /// Rows indexed by durable identity, built once at parse time. Without it
    /// every `row_for_identity` call (one per Prime worker per 2s tick) walked
    /// the whole roster and allocated a `Vec<&SessionRow>`. Both keys map to
    /// the same row when a resident/catalog merge produced one identity.
    index: HashMap<IdentityKey, usize>,
}

/// A durable row key. A worker may carry only one of the two, so identity
/// resolution looks up whichever it has and the index answers in O(1).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct IdentityKey {
    session_id: Option<String>,
    session_file_canon: Option<PathBuf>,
}

impl IdentityKey {
    fn by_id(id: &str) -> Self {
        Self {
            session_id: Some(id.to_string()),
            session_file_canon: None,
        }
    }

    fn by_file(canon: &Path) -> Self {
        Self {
            session_id: None,
            session_file_canon: Some(canon.to_path_buf()),
        }
    }
}

/// Build the identity index for a finished roster. Called once per load.
fn build_index(rows: &[SessionRow]) -> HashMap<IdentityKey, usize> {
    let mut index = HashMap::with_capacity(rows.len() * 2);
    for (i, row) in rows.iter().enumerate() {
        index.insert(IdentityKey::by_id(&row.session_id), i);
        index.insert(IdentityKey::by_file(&row.session_file_canon), i);
    }
    index
}

impl Snapshot {
    /// Assemble a snapshot from finished rows, building the identity index.
    pub(crate) fn new(
        rows: Vec<SessionRow>,
        error: Option<String>,
        resident_ready: bool,
    ) -> Self {
        let index = build_index(&rows);
        Self {
            rows,
            error,
            resident_ready,
            index,
        }
    }

    /// Resolve the row that belongs to a worker using only durable identity.
    /// An active id is never treated as a session identity.
    pub fn row_for(&self, worker: &Worker) -> Option<&SessionRow> {
        self.row_for_identity(
            worker.prime_session_id.as_deref(),
            worker.prime_session_file.as_deref(),
        )
    }

    pub fn row_for_identity(
        &self,
        session_id: Option<&str>,
        session_file: Option<&Path>,
    ) -> Option<&SessionRow> {
        if session_id.is_none() && session_file.is_none() {
            return None;
        }
        // The worker's file is not a parsed row, so canonicalize it once here
        // rather than once per row; the row side is already cached.
        let target_canon = session_file.map(canonical);
        // Two O(1) lookups instead of a full-roster scan plus a Vec alloc.
        let mut found: Vec<usize> = Vec::with_capacity(2);
        if let Some(id) = session_id {
            if let Some(&i) = self.index.get(&IdentityKey::by_id(id)) {
                found.push(i);
            }
        }
        if let Some(target) = target_canon.as_ref() {
            if let Some(&i) = self.index.get(&IdentityKey::by_file(target)) {
                if !found.contains(&i) {
                    found.push(i);
                }
            }
        }
        let first = self.rows.get(*found.first()?)?;
        // The roster merges the resident and catalog views of the same
        // conversation. They are one identity when either key agrees, so the
        // duplicate is reduced before ambiguity is judged.
        if found.iter().skip(1).any(|&i| {
            let other = &self.rows[i];
            !(other.session_id == first.session_id
                || other.session_file_canon == first.session_file_canon)
        }) {
            return None;
        }
        Some(first)
    }

    /// The active id is only meaningful for a resident worker. Archived saved
    /// rows can contain a stale value, which must never be used for `stop`.
    pub fn active_session_id(&self, worker: &Worker) -> Option<&str> {
        self.row_for(worker)
            .filter(|row| row.resident)
            .and_then(|row| row.active_session_id.as_deref())
    }

    /// Prime status plus the tmux fallback for a worker without a resolvable
    /// roster row.
    pub fn status_for(&self, worker: &Worker, pane_live: bool) -> Option<PrimeStatus> {
        let row = self.row_for(worker)?;
        Some(status_for_row(row, pane_live))
    }
}