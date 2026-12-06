//! Prime status mapping and the durable-identity predicate.

use crate::registry::Worker;

use super::snapshot::SessionRow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimeStatus {
    Running,
    Waiting,
    Paused,
    Exited,
}

impl PrimeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PrimeStatus::Running => "running",
            PrimeStatus::Waiting => "waiting",
            PrimeStatus::Paused => "paused",
            PrimeStatus::Exited => "exited",
        }
    }
}

pub fn has_identity(worker: &Worker) -> bool {
    worker.prime_session_id.is_some() || worker.prime_session_file.is_some()
}

pub fn status_for_row(row: &SessionRow, pane_live: bool) -> PrimeStatus {
    if row.lifecycle == "archived" || row.lifecycle == "crash" {
        return PrimeStatus::Paused;
    }
    if row.resident {
        if row.activity == "working" || row.is_streaming {
            return PrimeStatus::Running;
        }
        return PrimeStatus::Waiting;
    }
    if pane_live {
        PrimeStatus::Waiting
    } else {
        PrimeStatus::Exited
    }
}
