use crate::registry::Worker;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct SpawnRequest {
    pub name: String,
    pub harness: String,
    pub task: String,
    pub dir: Option<PathBuf>,
    /// Resume the previous conversation in the worker's session directory,
    /// for any harness that declares `resume_args`. New workers always start
    /// fresh; restart and restore resume.
    pub resume: bool,
    /// Start a new conversation instead of resuming. Used by
    /// `mx worker restart --fresh`.
    pub fresh: bool,
    /// Preserve the original creation time when restarting.
    pub created: Option<u64>,
    /// Preserve the original orchestrator when restarting.
    pub orchestrator: Option<String>,
    /// Preserve the original parent when restarting.
    pub parent: Option<String>,
    /// Durable Prime identity propagated by restart/restore.
    pub prime_session_file: Option<PathBuf>,
    pub prime_session_id: Option<String>,
    /// Requested mx tool policy. `None` means "inherit from the parent"; for
    /// an orchestrator that resolves to every tool.
    pub mx_tools: Option<String>,
    /// Shared objective slug this worker belongs to. Empty means none.
    pub objective: String,
    /// Model pinned on the harness command line. Empty means the harness
    /// default; a non-empty value requires `model_args` in the harness config
    /// and fails the spawn otherwise instead of being dropped.
    pub model: String,
    /// Declared memory footprint in MB. `None` means "undeclared": a team
    /// with a memory budget then assumes an even share of it. The field is
    /// consumed only by the streaming budget; no per-worker memory limit
    /// reads it.
    pub memory_mb: Option<u64>,
    /// Write the record and stop: the harness is not launched until
    /// `mx worker approve NAME`. Set by `spawn --approve` and by
    /// `general.default_approve`.
    pub pending: bool,
    /// Seconds the pending worker may wait for approval. 0 means no deadline;
    /// the config default applies when this is left at 0.
    pub approve_timeout_secs: u64,
    /// Hook argv computed by the caller before a disruptive step (a restart's
    /// session kill, a pending spawn's first pass). `spawn` reuses it instead
    /// of running the hook a second time.
    pub hook_args: Option<Vec<String>>,
}

pub struct Spawned {
    pub agent: Worker,
    pub warnings: Vec<String>,
}

/// True for a harness (built-in or alias) whose real state lives in the
/// Prime daemon roster rather than its tmux pane.
fn is_prime_harness(name: &str) -> bool {
    crate::harness::HarnessKind::from_name(name)
        .driver()
        .status_source()
        == crate::harness::StatusSource::PrimeRoster
}

/// A harness whose real state lives in a daemon roster needs the Prime
/// snapshot machinery; every other harness is judged by its tmux pane.
fn needs_prime_roster(w: &Worker) -> bool {
    is_prime_harness(&w.harness) && crate::prime::has_identity(w)
}

fn inherited_tools(root: &Path, parent: &str) -> Result<crate::policy::ToolPolicy, String> {
    if parent.is_empty() {
        return Ok(crate::policy::ToolPolicy::all());
    }
    Ok(crate::registry::find(root, parent)?
        .and_then(|record| record.mx_tools)
        .map(crate::policy::ToolPolicy::from_names)
        .unwrap_or_else(crate::policy::ToolPolicy::all))
}

fn policy_for_record(worker: &Worker) -> crate::policy::ToolPolicy {
    worker
        .mx_tools
        .as_ref()
        .map(|names| crate::policy::ToolPolicy::from_names(names.iter().cloned()))
        .unwrap_or_else(crate::policy::ToolPolicy::all)
}

mod approve;
mod broadcast;
mod diagnose;
mod health;
mod hooks;
mod identity;
mod kill;
mod prime_identity;
mod refresh;
mod restart;
mod session;
mod spawn;
mod spawn_support;
mod status;
mod team;
mod team_spawn;
mod tree;
mod wait;

pub use approve::*;
pub use broadcast::*;
pub(crate) use diagnose::*;
pub use health::*;
pub(crate) use hooks::*;
pub use identity::*;
pub use kill::*;
pub use prime_identity::*;
pub use refresh::*;
pub use restart::*;
pub(crate) use session::*;
pub use spawn::*;
pub(crate) use spawn_support::*;
pub use status::*;
pub use team::*;
pub use team_spawn::*;
pub use tree::*;
pub use wait::*;
