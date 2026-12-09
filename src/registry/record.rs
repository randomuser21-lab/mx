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

/// How a status write reaches a record. Frozen by SPEC-01
/// (`docs/correction-spec-transitions.md` §6): a new write path adds a
/// variant here *and* a column to the spec §4 matrix in the same commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
// SPEC-01 freezes the full via set; Refresh/Approve/Deny/Sweep/Kill are
// exercised by unit tests and wired by their owning waves, not yet by
// production callers in this one.
#[allow(dead_code)]
pub(crate) enum TransitionVia {
    /// `set_status` (CLI / MCP / dashboard / submit-result).
    Direct,
    /// Merge of the per-worker status channel (`registry::status`).
    Channel,
    /// Refresh synthesis (`exited`, `exited -> waiting`, bounded turn failure).
    Refresh,
    /// Explicit `restart_with`.
    Restart,
    /// Automatic restore after a reboot / dashboard start.
    Restore,
    /// `approve` of a pending request.
    Approve,
    /// Explicit `deny` of a pending request.
    Deny,
    /// Approval-deadline sweep during refresh.
    Sweep,
    /// `kill` without `--forget` (target `killed`).
    Kill,
    /// `send_as` marking the recipient running.
    Send,
}

/// Whether `from -> to` may be written `via` (SPEC-01 §4/§6).
///
/// Terminals are absorbing for status writes: `killed`/`denied` never leave
/// (and `killed` is never a Direct/Channel target), `done`/`error`/`paused`
/// revive only through an explicit restart, and `pending` leaves only via
/// approve/deny/sweep. Birth (a fresh spawn), record removal and rollbacks
/// are not transitions and never call this helper. The classification
/// predicates in `worker::identity` (`is_terminal_status` /
/// `is_finished_status`) are deliberately not this function: they classify
/// for refresh/restore/wait, they do not authorize a write.
pub(crate) fn can_transition(from: &str, to: &str, via: TransitionVia) -> bool {
    // Every status the system knows (SPEC-01 §1), and the persisted subset:
    // `exited` is a refresh synthesis that never reaches disk.
    const KNOWN: &[&str] = &[
        "pending", "running", "waiting", "done", "error", "paused", "denied", "killed", "exited",
    ];
    const PERSISTED: &[&str] = &[
        "pending", "running", "waiting", "done", "error", "paused", "denied", "killed",
    ];
    match via {
        TransitionVia::Direct | TransitionVia::Channel => {
            SETTABLE_STATUSES.contains(&to)
                && (from == to || matches!(from, "running" | "waiting"))
        }
        TransitionVia::Refresh => {
            (from == to && KNOWN.contains(&from))
                || (to == "exited" && matches!(from, "running" | "waiting"))
                || (to == "waiting" && from == "exited")
                || (to == "error" && matches!(from, "running" | "waiting"))
        }
        TransitionVia::Send => {
            (from == to && PERSISTED.contains(&from))
                || (to == "running" && matches!(from, "running" | "waiting"))
        }
        TransitionVia::Restart => {
            matches!(to, "running" | "waiting")
                && matches!(
                    from,
                    "running" | "waiting" | "done" | "error" | "paused" | "exited"
                )
        }
        TransitionVia::Restore => {
            matches!(to, "running" | "waiting")
                && matches!(from, "running" | "waiting" | "exited")
        }
        TransitionVia::Approve => from == "pending" && matches!(to, "running" | "waiting"),
        TransitionVia::Deny | TransitionVia::Sweep => from == "pending" && to == "denied",
        TransitionVia::Kill => {
            to == "killed"
                && matches!(
                    from,
                    "running" | "waiting" | "done" | "error" | "paused"
                )
        }
    }
}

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

#[cfg(test)]
mod transition_tests {
    use super::{can_transition, TransitionVia};

    /// SPEC-01 §4 rows that LC-01 pins: Direct and Channel share one rule.
    #[test]
    fn direct_and_channel_refuse_every_terminal_or_pending_revival() {
        for via in [TransitionVia::Direct, TransitionVia::Channel] {
            for from in ["pending", "done", "error", "paused", "denied", "killed", "exited"] {
                assert!(
                    !can_transition(from, "running", via),
                    "{from} -> running via {via:?} must be refused"
                );
            }
            // `killed` is never a Direct/Channel target nor source, and
            // `pending`/`denied`/`exited` are not settable either.
            for to in ["killed", "pending", "denied", "exited"] {
                assert!(!can_transition("running", to, via), "running -> {to}");
                assert!(!can_transition(to, to, via), "{to} -> {to} (identity)");
            }
            // Living workers move freely inside the settable vocabulary, and
            // an identity no-op on a settable terminal (repeated
            // `submit-result` on `done`) stays legal (SPEC-01 D4).
            assert!(can_transition("running", "done", via));
            assert!(can_transition("waiting", "running", via));
            assert!(can_transition("done", "done", via));
            assert!(can_transition("paused", "paused", via));
        }
    }

    #[test]
    fn restart_revives_settled_workers_but_never_pending_denied_or_killed() {
        for from in ["running", "waiting", "done", "error", "paused", "exited"] {
            assert!(can_transition(from, "running", TransitionVia::Restart), "{from}");
            assert!(can_transition(from, "waiting", TransitionVia::Restart), "{from}");
        }
        for from in ["pending", "denied", "killed"] {
            assert!(!can_transition(from, "running", TransitionVia::Restart), "{from}");
        }
        // Restore is narrower still: only living (or synthesized-exited)
        // workers automatic respawn, never a pending request (LC-02).
        for from in ["running", "waiting", "exited"] {
            assert!(can_transition(from, "running", TransitionVia::Restore), "{from}");
        }
        for from in ["pending", "done", "error", "paused", "denied", "killed"] {
            assert!(!can_transition(from, "running", TransitionVia::Restore), "{from}");
        }
    }

    #[test]
    fn pending_leaves_only_via_approve_deny_or_sweep() {
        assert!(can_transition("pending", "running", TransitionVia::Approve));
        assert!(can_transition("pending", "denied", TransitionVia::Deny));
        assert!(can_transition("pending", "denied", TransitionVia::Sweep));
        assert!(!can_transition("pending", "killed", TransitionVia::Kill));
        assert!(!can_transition("running", "denied", TransitionVia::Deny));
        // Refresh synthesis: living -> exited, exited -> waiting, never
        // out of pending (only approve/deny/sweep move it).
        assert!(can_transition("running", "exited", TransitionVia::Refresh));
        assert!(can_transition("exited", "waiting", TransitionVia::Refresh));
        assert!(!can_transition("pending", "exited", TransitionVia::Refresh));
        assert!(!can_transition("done", "exited", TransitionVia::Refresh));
        // Send may mark a living worker running, never revive pending/exited.
        assert!(can_transition("waiting", "running", TransitionVia::Send));
        assert!(!can_transition("pending", "running", TransitionVia::Send));
        assert!(!can_transition("done", "running", TransitionVia::Send));
    }
}
