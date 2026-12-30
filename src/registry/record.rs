use std::collections::HashMap;
use std::io::Read as _;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, LazyLock, Mutex,
};

/// Every status a record may carry on disk, in canonical order (SPEC-01 §1).
/// `pending` (approval) is set at spawn and only leaves through
/// approve/deny/sweep; `denied` is written by deny and the approval sweep.
/// `exited` is synthesized by refresh and never persisted, so it is not here
/// but in [`KNOWN_STATUSES`]. This is the one definition of the persisted
/// vocabulary: the transition matrix below and `mx worker status`'s reader
/// both derive from it rather than recopying it.
pub(crate) const RECORD_STATUSES: &[&str] = &[
    "pending", "running", "waiting", "done", "error", "paused", "denied", "killed",
];

/// Statuses that must not be overwritten by a refresh or counted as pending.
///
/// `denied` is terminal because a refused request never starts: a `wait` that
/// counted it as pending would block for the whole timeout on a worker that
/// will never run.
///
/// It classifies a record, so it lives beside [`RECORD_STATUSES`] rather than
/// in `worker`, where it used to force `registry -> worker` for a test.
/// `worker` re-exports both names, so the call sites are unchanged.
pub(crate) fn is_terminal_status(status: &str) -> bool {
    matches!(status, "killed" | "done" | "error" | "paused" | "denied")
}

/// Terminal statuses plus the synthesized `exited` state.
pub(crate) fn is_finished_status(status: &str) -> bool {
    is_terminal_status(status) || status == "exited"
}

/// [`RECORD_STATUSES`] plus the one status this build synthesizes and never
/// writes (`exited`, see `worker::refresh`). A record may be *read* with any of
/// these, so the transition matrix accepts them as a `from`.
pub(crate) const KNOWN_STATUSES: &[&str] = &[
    "pending", "running", "waiting", "done", "error", "paused", "denied", "killed", "exited",
];

/// The statuses a worker may set itself: everything except `killed`, which is
/// the record of a closed session and only `mx worker kill` may write it. The
/// `mx worker status` accepts exactly this list.
pub(crate) const SETTABLE_STATUSES: &[&str] = &["running", "waiting", "done", "error", "paused"];

/// How a status write reaches a record. Frozen by SPEC-01
/// (SPEC-01 §6): a new write path adds a
/// variant here *and* a column to the spec §4 matrix in the same commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TransitionVia {
    /// `set_status` (CLI / dashboard / submit-result).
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
    // The vocabulary is defined once, above: `KNOWN_STATUSES` is everything a
    // record may be read with, `RECORD_STATUSES` the persisted subset.
    const KNOWN: &[&str] = KNOWN_STATUSES;
    const PERSISTED: &[&str] = RECORD_STATUSES;
    match via {
        TransitionVia::Direct | TransitionVia::Channel => {
            SETTABLE_STATUSES.contains(&to) && (from == to || matches!(from, "running" | "waiting"))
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
            matches!(to, "running" | "waiting") && matches!(from, "running" | "waiting" | "exited")
        }
        TransitionVia::Approve => from == "pending" && matches!(to, "running" | "waiting"),
        TransitionVia::Deny | TransitionVia::Sweep => from == "pending" && to == "denied",
        TransitionVia::Kill => {
            to == "killed" && matches!(from, "running" | "waiting" | "done" | "error" | "paused")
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
    /// Unique token of this incarnation, minted at creation (fresh spawn)
    /// and at every restart; preserved across a resume/restore/approve of
    /// the same incarnation, which rewrites the record under the same
    /// token. Empty on a legacy record written before the token existed:
    /// such records keep their historical `(created, session)` identity
    /// (see `same_incarnation`), so they stay readable and matchable --
    /// they are never refused. A successor born in the same second under
    /// the same deterministic session differs only here, which is the
    /// point: `created` + `session` alone cannot tell incarnations apart.
    pub incarnation: Box<str>,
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
    /// Slug of the shared objective this worker was spawned for. Empty means
    /// it answers to nobody but its parent. A slug, not a path: the text lives
    /// in `.mx/objectives/<slug>.md` and is read at spawn time.
    pub objective: Box<str>,
    /// Model pinned at spawn, empty for the harness default. Recorded so a
    /// restart rebuilds the same command line.
    pub model: Arc<str>,
    pub launch: Launch,
    /// Liveness of the harness as of the last `refresh_statuses` pass.
    ///
    /// Presentation only: it is not part of the record (see `write_json`), so
    /// the on-disk bytes stay identical and `restore`'s record compare
    /// is unaffected. A wedged harness keeps `status: "running"`; this is what
    /// tells the two apart.
    pub health: crate::registry::Health,
    /// Seconds since the pane last wrote, `None` when tmux reported no
    /// activity timestamp or this thread never refreshed.
    pub last_output_secs: Option<u64>,
    /// Consecutive turn-failure re-checks seen for the bounded retry. Runtime
    /// only, like `health`, with one exception: on a record whose status is
    /// `error`, a non-zero count says that mx inferred that error from the
    /// screen (see [`Worker::error_is_inferred`]), and only then is it written.
    pub turn_failures: u32,
    /// The next turn-failure check. Runtime only.
    pub turn_retry_at: Option<TurnRecheck>,
    /// Derived idle signal: a `running` worker whose activity clock has passed
    /// `general.idle_timeout_secs`. Presentation only, never persisted; it is
    /// recomputed on every `refresh_statuses` pass and makes `status_label`
    /// surface the worker as `waiting` so a stuck worker is visible.
    pub idle: bool,
}

/// How the harness of a record was, or is being, launched. On disk only.
#[derive(Clone, Debug, Default)]
pub(crate) struct Launch {
    /// When a launch began (unix seconds), until its session is up. The record
    /// is written first, so for that time a missing session means nothing: see
    /// [`Worker::is_starting`].
    pub starting: Option<u64>,
    /// The task goes in as keystrokes and has not been typed yet: a relaunch
    /// has to deliver it. See [`Worker::clear_launch_marks`].
    pub undelivered: bool,
    /// Id of the harness conversation, for the harnesses that let mx choose
    /// it. A restart and a restore keep it. Empty on an older record.
    pub conversation: Box<str>,
}

/// How long a launch may leave its record without a session. The tmux calls of
/// a launch add up to half of this at worst; past it the launcher is dead.
const STARTING_SECS: u64 = 60;

/// A scheduled turn-failure check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TurnRecheck {
    /// When it is due (unix seconds).
    pub at: u64,
    /// Hash of the screen the current failure was first seen on, 0 when no
    /// failure is pending.
    pub screen: u64,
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
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = cache.get(text) {
        return existing.clone();
    }
    let value: Arc<str> = Arc::from(text);
    cache.insert(text.into(), value.clone());
    value
}

/// Process-wide counter mixed into every minted token, so two tokens from
/// this process differ even in the same nanosecond if the OS source ever
/// repeated itself.
static INCARNATION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One `SplitMix64` step, for the `/dev/urandom`-unavailable fallback below:
/// neither random nor sequential on its own, only ever combined with pid,
/// time and the call counter.
fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Mint a fresh incarnation token: 16 bytes from `/dev/urandom`, hex
/// encoded (32 lowercase hex chars). Zero dependencies, like the rest of
/// the crate. When the OS source cannot be read, fall back to a
/// time/pid/counter mix (`splitmix64` twice), so successive calls in the
/// same second still differ; the counter alone is predictable, which is
/// why it is only ever combined, never used as the whole token.
pub(crate) fn new_incarnation_token() -> Box<str> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let counter = INCARNATION_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 16];
    let from_os = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !from_os {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seed = splitmix64(
            (nanos as u64)
                ^ ((nanos >> 64) as u64).rotate_left(32)
                ^ u64::from(std::process::id()).rotate_left(21)
                ^ counter.wrapping_mul(0xbf58_476d_1ce4_e5b9),
        );
        bytes[..8].copy_from_slice(&splitmix64(seed).to_le_bytes());
        bytes[8..].copy_from_slice(&splitmix64(seed ^ counter.wrapping_add(1)).to_le_bytes());
    }
    let mut out = String::with_capacity(32);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out.into_boxed_str()
}

/// A random UUID (version 4).
pub(crate) fn new_conversation_id() -> Box<str> {
    let hex = new_incarnation_token();
    let variant = match hex.as_bytes()[16] {
        b'0' | b'4' | b'8' | b'c' => '8',
        b'1' | b'5' | b'9' | b'd' => '9',
        b'2' | b'6' | b'a' | b'e' => 'a',
        _ => 'b',
    };
    format!(
        "{}-{}-4{}-{variant}{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..]
    )
    .into()
}

impl Worker {
    /// Whether a launch is under way: the session of this worker is about to
    /// exist, so its absence is not an exit. False again after
    /// [`STARTING_SECS`], for a launcher that died.
    pub(crate) fn is_starting(&self) -> bool {
        matches!(&*self.status, "running" | "waiting")
            && self
                .launch
                .starting
                .is_some_and(|at| crate::util::now_secs().abs_diff(at) < STARTING_SECS)
    }

    /// Drop what an interrupted launch left in the record, once a message or a
    /// report shows that the harness runs. `has_work`: it was also given
    /// something to do since, by a message or by hand, so that a relaunch
    /// continues that instead of typing the original task. True when the
    /// record changed.
    pub(crate) fn clear_launch_marks(&mut self, has_work: bool) -> bool {
        // A launch that is still under way clears its own mark.
        let stale = self.launch.starting.is_some() && !self.is_starting();
        if stale {
            self.launch.starting = None;
        }
        let typed = has_work && std::mem::take(&mut self.launch.undelivered);
        stale || typed
    }

    /// THE incarnation identity comparison, for every site that used to
    /// match on `(created, session)`: two records are the same
    /// incarnation only when session, `created` AND incarnation token
    /// all agree. Keeping `created` in the identity is deliberate: it
    /// was half the historical identity (a record rewritten under a new
    /// `created` is a respawn, token or not), and every legitimate
    /// rewrite of the same incarnation -- restore, approve, status
    /// merge -- preserves it together with the token.
    ///
    /// Token rules (retrocompat): the token is what separates the
    /// same-second successor, whose `created` and session tie with its
    /// predecessor's. When NEITHER record carries a token (a legacy
    /// record written before the token existed, matched against a
    /// snapshot of itself), identity is exactly the historical
    /// `(created, session)`, so legacy records stay matchable and are
    /// never refused. A mixed pair (one side tokened, one legacy) is
    /// never the same incarnation: the tokened side was minted by a
    /// spawn/restart the legacy snapshot predates, which is exactly
    /// the stale-writer case this closes.
    pub(crate) fn same_incarnation(&self, other: &Worker) -> bool {
        if self.session != other.session || self.created != other.created {
            return false;
        }
        match (self.incarnation.is_empty(), other.incarnation.is_empty()) {
            (false, false) => self.incarnation == other.incarnation,
            (true, true) => true,
            _ => false,
        }
    }

    /// Owned `(session, created, token)` key for map-based identity
    /// tracking (`wait`'s first-seen table): equality of keys is
    /// exactly `same_incarnation`. A legacy record's effective token
    /// is the fixed `legacy` marker (a hex token can never collide
    /// with that spelling); its `created` element carries the
    /// historical distinction.
    pub(crate) fn incarnation_key(&self) -> (Box<str>, u64, Box<str>) {
        let token: Box<str> = if self.incarnation.is_empty() {
            "legacy".into()
        } else {
            self.incarnation.clone()
        };
        (self.session.clone(), self.created, token)
    }

    /// Whether mx wrote this `error` itself, from what the screen showed,
    /// rather than on a report.
    pub(crate) fn error_is_inferred(&self) -> bool {
        &*self.status == "error" && self.turn_failures > 0
    }

    /// The status a report (`Direct` or `Channel`) is judged from. The worker
    /// never left `running` as far as it knows when the error is only
    /// inferred, so its own report must still land.
    pub(crate) fn reported_status(&self) -> &str {
        if self.error_is_inferred() {
            "running"
        } else {
            &self.status
        }
    }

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
            for from in [
                "pending", "done", "error", "paused", "denied", "killed", "exited",
            ] {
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
            assert!(
                can_transition(from, "running", TransitionVia::Restart),
                "{from}"
            );
            assert!(
                can_transition(from, "waiting", TransitionVia::Restart),
                "{from}"
            );
        }
        for from in ["pending", "denied", "killed"] {
            assert!(
                !can_transition(from, "running", TransitionVia::Restart),
                "{from}"
            );
        }
        // Restore is narrower still: only living (or synthesized-exited)
        // workers automatic respawn, never a pending request (LC-02).
        for from in ["running", "waiting", "exited"] {
            assert!(
                can_transition(from, "running", TransitionVia::Restore),
                "{from}"
            );
        }
        for from in ["pending", "done", "error", "paused", "denied", "killed"] {
            assert!(
                !can_transition(from, "running", TransitionVia::Restore),
                "{from}"
            );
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
