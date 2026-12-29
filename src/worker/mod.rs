use crate::registry::Worker;
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct SpawnRequest {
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
    /// Preserve the original incarnation token when relaunching the SAME
    /// incarnation (restore after a reboot, approve of a pending record).
    /// `None` -- a fresh spawn, and every restart -- mints a new token in
    /// `build_record`. An empty `Some` is treated like `None` (a legacy
    /// record has no token to preserve).
    pub incarnation: Option<String>,
    /// Preserve the original orchestrator when restarting.
    pub orchestrator: Option<String>,
    /// Preserve the original parent when restarting.
    pub parent: Option<String>,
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
}

pub(crate) struct Spawned {
    pub agent: Worker,
    pub warnings: Vec<String>,
    /// The session is up but the task was never typed into it: the reason,
    /// also present in `warnings`. The worker is kept, and a caller must not
    /// report a success.
    pub undelivered: Option<String>,
}

mod approve;
mod broadcast;
mod conversation;
mod diagnose;
mod health;
mod kill;
mod refresh;
mod reserve;
mod restart;
mod session;
mod spawn;
mod spawn_support;
mod status;
mod team;
mod team_spawn;
mod tree;
mod wait;

pub(crate) use crate::identity::*;
pub(crate) use approve::*;
pub(crate) use broadcast::*;
pub(crate) use conversation::*;
pub(crate) use diagnose::*;
pub(crate) use health::*;
pub(crate) use kill::*;
pub(crate) use refresh::*;
pub(crate) use reserve::*;
pub(crate) use restart::*;
pub(crate) use session::*;
pub(crate) use spawn::*;
pub(crate) use spawn_support::*;
pub(crate) use status::*;
pub(crate) use team::*;
pub(crate) use team_spawn::*;
pub(crate) use tree::*;
pub(crate) use wait::*;
