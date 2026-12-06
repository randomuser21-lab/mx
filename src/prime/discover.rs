//! Spawn-time discovery of the session a freshly launched worker owns.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::registry::Worker;
use crate::util::parse_rfc3339_secs;

use super::run_child::canonical;
use super::snapshot::{SessionRow, Snapshot};

/// Creation-time tolerance. A session file can be written just before tmux
/// records the worker, and discovery may observe it several seconds later.
const CREATED_BEFORE: u64 = 5;
const CREATED_AFTER: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discovery {
    Found {
        session_id: String,
        session_file: PathBuf,
    },
    Ambiguous,
    None,
}

impl Snapshot {
    /// Associate a worker launched without identity with exactly one session.
    /// The cwd and creation window narrow the roster; ids already claimed by
    /// another mx worker are excluded. More than one candidate stays
    /// ambiguous rather than guessing between two conversations.
    pub fn discover(
        &self,
        worker: &Worker,
        reference_secs: u64,
        claimed: &HashSet<String>,
    ) -> Discovery {
        let worker_dir = canonical(&worker.dir);
        let mut candidates: Vec<&SessionRow> = Vec::new();
        for row in &self.rows {
            if !row.resident {
                continue;
            }
            if row.cwd_canon != worker_dir {
                continue;
            }
            if claimed.contains(&row.session_id)
                || claimed.contains(row.session_file.to_string_lossy().as_ref())
            {
                continue;
            }
            let Some(created) = row.created.as_deref().and_then(parse_rfc3339_secs) else {
                continue;
            };
            if created < reference_secs.saturating_sub(CREATED_BEFORE)
                || created > reference_secs.saturating_add(CREATED_AFTER)
            {
                continue;
            }
            if !candidates
                .iter()
                .any(|existing| existing.session_id == row.session_id)
            {
                candidates.push(row);
            }
        }
        match candidates.as_slice() {
            [] => Discovery::None,
            [row] => Discovery::Found {
                session_id: row.session_id.clone(),
                session_file: row.session_file.clone(),
            },
            _ => Discovery::Ambiguous,
        }
    }
}
