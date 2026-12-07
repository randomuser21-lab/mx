use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

/// Every status a record may carry, in canonical order. `exited` is
/// synthesized by refresh and never persisted; `pending` (approval) is set at
/// spawn and never through a status write. This is the one definition of the
/// vocabulary; every other list derives from it.
pub(crate) const RECORD_STATUSES: &[&str] =
    &["running", "waiting", "done", "error", "paused", "killed"];

/// The statuses a worker may set itself: everything except `killed`, which is
/// the record of a closed session and only `mx worker kill` may write it. The
/// MCP `set_worker_status` schema enumerates exactly this list.
pub(crate) const SETTABLE_STATUSES: &[&str] = &["running", "waiting", "done", "error", "paused"];

/// A record's text fields are boxed strings rather than `String`s: the
/// dashboard keeps two of these lists alive between refreshes, so eight bytes
/// per field is 112 bytes per record, and at 2000 workers that is most of a
/// megabyte of resident memory for capacity nothing ever uses. A `Box<str>`
/// cannot be pushed into, which is the point: every mutation site builds a new
/// value instead of growing an allocation in place.
///
/// The fields whose value comes from a small closed set (`harness`, `status`,
/// `socket`, `model`) are `Arc<str>` instead, interned through
/// [`intern`]: 2000 records that all say `running` and `omp` hold one
/// allocation between them, not 2000. The saving is 0.32 MB at 1000 workers
/// and 0.64 MB at 2000, and it costs one atomic increment per clone.
#[derive(Clone, Debug)]
pub(crate) struct Worker {
    pub name: Box<str>,
    pub harness: Arc<str>,
    pub task: Box<str>,
    pub dir: Box<std::path::Path>,
    pub session: Box<str>,
    pub created: u64,
    pub updated: u64,
    pub status: Arc<str>,
    pub orchestrator: Box<str>,
    /// Name of the mx agent that spawned this one. Empty for agents started
    /// directly from the orchestrator session.
    pub parent: Box<str>,
    pub depth: usize,
    /// tmux socket the session lives on. Empty means the legacy shared server.
    pub socket: Arc<str>,
    /// mx tools this worker may use. `None` (key absent or null) means every
    /// tool, so records written before the policy existed keep working.
    pub mx_tools: Option<Vec<String>>,
    /// Slug of the shared objective this worker was spawned for. Empty means
    /// it answers to nobody but its parent. A slug, not a path: the text lives
    /// in `.mx/objectives/<slug>.md` and is read at spawn time.
    pub objective: Box<str>,
    /// Model pinned at spawn, empty for the harness default. Recorded so a
    /// restart rebuilds the same command line.
    pub model: Arc<str>,
    /// Liveness of the harness as of the last `refresh_statuses` pass.
    ///
    /// Presentation only: it is not part of the record (see `write_json`), so
    /// the on-disk bytes stay identical and `respawn_record`'s record compare
    /// is unaffected. A wedged harness keeps `status: "running"`; this is what
    /// tells the two apart.
    pub health: crate::worker::Health,
    /// Seconds since the pane last wrote, `None` when tmux reported no
    /// activity timestamp or this thread never refreshed.
    pub last_output_secs: Option<u64>,
    /// Consecutive turn-failure re-checks seen for the bounded retry, and the
    /// next time one is due (unix seconds). Runtime only, like `health`: not
    /// part of the record (`write_json`), so the on-disk bytes stay
    /// identical and a fresh dashboard gives a worker a fresh budget.
    pub turn_failures: u32,
    pub turn_retry_at: Option<u64>,
    /// Derived idle signal: a `running` worker whose activity clock has passed
    /// `general.idle_timeout_secs`. Presentation only, never persisted; it is
    /// recomputed on every `refresh_statuses` pass and makes `status_label`
    /// surface the worker as `waiting` so a stuck worker is visible.
    pub idle: bool,
}

/// Share one allocation for a value drawn from a small closed set.
///
/// The cache is process-wide and never evicted: its keys are the distinct
/// values of `harness`, `status`, `socket` and `model`, so it holds
/// a handful of short strings however many records are parsed. A poisoned lock
/// is taken as-is: the cache is a copy of data that still exists in every
/// record, so losing it costs memory, never correctness.
pub(crate) fn intern(text: &str) -> Arc<str> {
    static CACHE: LazyLock<Mutex<HashMap<Box<str>, Arc<str>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = cache.get(text) {
        return existing.clone();
    }
    let value: Arc<str> = Arc::from(text);
    cache.insert(text.into(), value.clone());
    value
}

impl Worker {
    pub(crate) fn status_label(&self) -> &str {
        // A running worker that has been idle past the configured timeout is
        // surfaced as waiting without touching the persisted status.
        if self.idle && &*self.status == "running" {
            return "waiting";
        }
        match &*self.status {
            "pending" => "pending",
            "denied" => "denied",
            "running" => "running",
            "waiting" => "waiting",
            "done" => "done",
            "error" => "error",
            "paused" => "paused",
            "killed" => "killed",
            "exited" => "exited",
            other => other,
        }
    }
}
