use crate::tmux::Tmux;
use super::{is_terminal_status, tmux_for, turn_failure_reason};
use crate::registry::Worker;
use std::time::Duration;

/// How long a pane may go without writing before mx calls it stalled.
///
/// 180 s is above every harness's think time on a normal turn, and below the
/// point where an orchestrator has already launched the next wave over a
/// harness that stopped making progress.
pub(crate) const STALL_AFTER_SECS: u64 = 180;

/// How long a pane must be quiet before `wait --idle` settles on it.
///
/// This is the 6 s the text-hash rule used, read from the activity stamp
/// `set_health` derives from the `#{window_activity}` column the status pass
/// already fetches, instead of a `capture-pane` fork per worker per tick.
pub(crate) const IDLE_SETTLE_SECS: u64 = 6;

/// How often the text-hash fallback samples a pane whose activity stamp is
/// unusable. The wait tick is 400 ms, so sampling every tick forked
/// `capture-pane` 2.5 times a second per worker; 2 s still puts three samples
/// inside the [`IDLE_SETTLE_SECS`] window.
pub(crate) const IDLE_SAMPLE: Duration = Duration::from_secs(2);

/// How long `wait` keeps waiting for a requested name that no record carries
/// before it calls the name a typo. A worker spawned by someone else while the
/// wait runs is legitimate, so the grace period is the whole difference
/// between "typo" and "slow spawn".
///
/// The seconds count is separate because the integration tests drive the
/// shipped binary and cannot import this crate's constants; they derive their
/// late-spawn delay from it instead of sleeping a number kept in sync by hand.
pub(crate) const UNKNOWN_NAME_GRACE_SECS: u64 = 2;
pub(crate) const UNKNOWN_NAME_GRACE: Duration = Duration::from_secs(UNKNOWN_NAME_GRACE_SECS);

/// Liveness of one worker's harness, derived from its pane.
///
/// Presentation only: it never writes back into `status`. A harness whose
/// provider answers 404 on every request keeps `status: "running"`, and a
/// transient 404 while a model list loads must not relabel a live worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Health {
    /// Nothing wrong mx can see: the pane is quiet, dead, or too young to
    /// judge.
    Ok,
    /// The pane is alive and its harness has not written for
    /// [`STALL_AFTER_SECS`].
    Stalled,
    /// The pane's tail names a cause the harness will not recover from.
    Error(String),
    /// mx could not look at the pane at all: tmux is unreachable.
    Unknown,
}

impl Health {
    /// The word `mx worker list --json` reports.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Stalled => "stalled",
            Health::Error(_) => "error",
            Health::Unknown => "unknown",
        }
    }
}

/// What a supervisor should do next with one worker, as reported by the
/// MCP `list_workers` tool (both views). Computed server-side so a caller
/// never has to re-derive it from status/health/idle combinations.
///
/// Presentation only, like [`Health`]: it never writes back into `status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attention {
    /// Nothing to do: paused, killed, denied, exited or an unknown status.
    None,
    /// Still working (including an idle `running` worker surfaced as
    /// `waiting`, and a `stalled` pane): wait for it to settle.
    Wait,
    /// Settled `done`/`error`: read its result from the inbox. The pure
    /// rule deliberately does not probe the outbox file (no IO, see
    /// [`attention_for`]); the record's own `has_outbox` field, emitted
    /// next to `attention`, says whether an outbox file exists.
    ReadInbox,
    /// `pending` approval: someone must approve (or deny) it first.
    ApproveNeeded,
    /// The pane tail named a cause the harness will not recover from
    /// ([`Health::Error`]): a human must intervene.
    HumanNeeded,
}

impl Attention {
    /// The word `list_workers` reports.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Attention::None => "none",
            Attention::Wait => "wait",
            Attention::ReadInbox => "read_inbox",
            Attention::ApproveNeeded => "approve_needed",
            Attention::HumanNeeded => "human_needed",
        }
    }
}

/// The [`Attention`] for one worker, from the fields already on the record
/// after a refresh: raw `status`, the derived `idle` label, and `health`.
///
/// Pure and IO-free by contract: it reads no file, tmux or clock, so it is
/// unit-testable on a hand-built record. That is why settled `done`/`error`
/// map to [`Attention::ReadInbox`] unconditionally (the simpler documented
/// rule) instead of probing for an outbox: `has_outbox` is emitted
/// separately for callers that want to confirm a file is there.
///
/// Priority, highest first (exactly one value is reported):
/// 1. `pending` -> `approve_needed` (nothing has launched to wait on);
/// 2. [`Health::Error`] -> `human_needed` (a diagnosed cause beats every
///    status reading, including a settled `error` the retry budget gave up
///    on, which carries both);
/// 3. settled `done`/`error` -> `read_inbox`;
/// 4. `running`/`waiting` by [`Worker::status_label`] (so an idle-derived
///    `waiting` counts, and a merely `stalled` pane stays `wait` rather
///    than escalating: only a diagnosed error escalates);
/// 5. anything else (`paused`/`killed`/`denied`/`exited`/unknown) -> `none`.
pub(crate) fn attention_for(worker: &Worker) -> Attention {
    if &*worker.status == "pending" {
        return Attention::ApproveNeeded;
    }
    if matches!(worker.health, Health::Error(_)) {
        return Attention::HumanNeeded;
    }
    if &*worker.status == "done" || &*worker.status == "error" {
        return Attention::ReadInbox;
    }
    match worker.status_label() {
        "running" | "waiting" => Attention::Wait,
        _ => Attention::None,
    }
}

/// One pane as the liveness rules see it, taken from the single
/// `list-panes -a` snapshot. Indexing panes by session keeps the per-worker
/// pass a hash hit instead of a rescan of every pane on the server.
pub(crate) struct Pane {
    pub(crate) alive: bool,
    pub(crate) activity: u64,
    /// `#{pane_current_command}`, quoted in the "binary is missing" reason.
    pub(crate) command: Box<str>,
}

/// Judge one worker's pane and record the verdict on the worker itself.
///
/// A capture is a fork, so the tail is read only when the pane has been quiet
/// long enough for the answer to matter: `list` on a healthy project still
/// costs one `list-panes -a` per socket and nothing else.
pub(crate) fn set_health(worker: &mut Worker, pane: Option<&Pane>, now: u64) {
    let Some(pane) = pane else {
        // No pane: the session is gone, which `status` already reports.
        worker.health = Health::Ok;
        worker.last_output_secs = None;
        return;
    };
    let last_output_secs = (pane.activity > 0).then(|| now.saturating_sub(pane.activity));
    worker.last_output_secs = last_output_secs;
    let quiet = last_output_secs.is_some_and(|secs| secs >= STALL_AFTER_SECS);
    if !pane.alive || !quiet || is_terminal_status(&worker.status) {
        worker.health = Health::Ok;
        return;
    }
    let health = match failing_tail(&tmux_for(worker), &worker.session, &pane.command) {
        Some(reason) => Health::Error(reason),
        None => Health::Stalled,
    };
    worker.health = health;
}

/// The terminal signature that explains why a live pane stopped making
/// progress, with the remedy the user needs, or `None` when the tail says
/// nothing mx recognises.
///
/// The capture is the only thing that needs a live tmux; the matching itself
/// is [`diagnose_tail`], kept pure so every branch is unit-testable.
pub(crate) fn failing_tail(
    tmux: &Tmux,
    session: &str,
    command: &str,
) -> Option<String> {
    let text = tmux.capture(session, 40).ok()?;
    diagnose_tail(&text, command)
}

/// Match a pane's captured tail against the signatures mx recognises and
/// return the user-facing diagnosis, or `None` when nothing matches.
///
/// The tail is a harness's (or a provider's) text, so it is sanitized before
/// it is matched and before any of it is quoted back. `command` is the
/// harness command line, quoted back for the "not installed" case.
pub(crate) fn diagnose_tail(text: &str, command: &str) -> Option<String> {
    let tail = crate::util::sanitize_terminal_text(text);
    let lower = tail.to_lowercase();
    // A turn the provider failed is the loop that used to leave a worker
    // "running" for hours; surface it here so a quiet stuck pane reads as an
    // error too. The bounded retry that ends in status=error lives in
    // `maybe_retry_turn_failure`.
    if let Some(reason) = turn_failure_reason(&tail) {
        return Some(reason);
    }
    if lower.contains("command not found") {
        return Some(format!(
            "the harness command `{}` is not installed",
            crate::util::display_safe(command, false)
        ));
    }
    if lower.contains("couldn't connect to") || lower.contains("connection refused") {
        return Some("the harness cannot reach its provider (connection refused)".to_string());
    }
    if lower.contains("erofs") || lower.contains("read-only file system") {
        return Some("the harness tried to write to a read-only file system".to_string());
    }
    if lower.contains("429") || lower.contains("daily usage limit exceeded") {
        return Some(match retry_after_secs(&lower) {
            Some(secs) => format!("provider quota exhausted; retry after {secs}s"),
            None => "provider quota exhausted".to_string(),
        });
    }
    // A 404 that names a model is the case that started this: every request
    // fails, the pane stays alive, and the status stays "running".
    if lower.contains("404") {
        if let Some(model) = quoted_after(&lower, "model") {
            return Some(format!(
                "model `{}` does not exist for the provider",
                crate::util::display_safe(model, false)
            ));
        }
    }
    None
}

/// The seconds a quota tail's `retry-after` carries, when it carries one.
/// `lower` is the already lowercased tail, so the slice at the hit is ASCII.
pub(crate) fn retry_after_secs(lower: &str) -> Option<u64> {
    let at = lower.find("retry-after")?;
    let rest = &lower[at + "retry-after".len()..];
    let digits: String = rest
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// The quoted value that follows `word` in an already lowercased tail, e.g.
/// the model in `Model 'deepseek-v4.1-flash-1017' not found`.
pub(crate) fn quoted_after<'a>(lower: &'a str, word: &str) -> Option<&'a str> {
    let rest = lower[lower.find(word)? + word.len()..].trim_start();
    let quote = rest.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let body = &rest[quote.len_utf8()..];
    Some(&body[..body.find(quote)?])
}
/// The `statuses:` note for a worker that is not idle: `(stalled 320s)` when
/// the pane has been quiet past the threshold, `(error)` when its tail names a
/// cause. The status word itself is untouched, and the reason is not repeated
/// here: the `errors:` clause carries it once per worker instead of twice.
pub(crate) fn health_note(worker: &Worker) -> String {
    match &worker.health {
        Health::Stalled => match worker.last_output_secs {
            Some(secs) => format!(" (stalled {secs}s)"),
            None => " (stalled)".to_string(),
        },
        Health::Error(_) => " (error)".to_string(),
        _ => String::new(),
    }
}

/// The worker's activity age in seconds for the idle clock: the pane's last
/// write when tmux reported one, otherwise the record's last update.
pub(crate) fn activity_age_secs(worker: &Worker, now: u64) -> u64 {
    worker
        .last_output_secs
        .unwrap_or_else(|| now.saturating_sub(worker.updated))
}

/// Whether a `running` worker has been quiet past `idle_timeout_secs` and so
/// should be surfaced as waiting. Pure so the derivation is unit-testable; 0
/// disables the check and keeps every worker as it is.
pub(crate) fn is_idle(worker: &Worker, idle_timeout_secs: u64, now: u64) -> bool {
    idle_timeout_secs > 0
        && &*worker.status == "running"
        && activity_age_secs(worker, now) >= idle_timeout_secs
}

#[cfg(test)]
mod tests {
    use super::*;
    fn worker(name: &str, parent: &str, objective: &str) -> Worker {
        Worker {
            incarnation: "".into(),
            name: name.into(),
            harness: "omp".into(),
            task: "".into(),
            dir: std::path::PathBuf::from("/tmp").into(),
            session: format!("mx-{name}").into(),
            created: 1,
            updated: 1,
            status: "running".into(),
            orchestrator: "".into(),
            parent: parent.into(),
            depth: usize::from(!parent.is_empty()),
            socket: "".into(),
            mx_tools: None,
            model: "".into(),
            objective: crate::objective::slug(objective).into(),
            health: Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    #[test]
    fn idle_timeout_surfaces_a_running_worker_as_waiting() {
        // Activity clock from the record: updated 100 s ago.
        let mut w = worker("stuck", "", "");
        w.updated = 1_000;
        let now = 1_100;
        // Disabled (0) never derives idle, whatever the age.
        assert!(!is_idle(&w, 0, now));
        // Below the timeout: still running.
        assert!(!is_idle(&w, 200, now));
        // At the timeout: derived idle, and the label flips to waiting while
        // the persisted status stays running.
        assert!(is_idle(&w, 100, now));
        w.idle = true;
        assert_eq!(w.status_label(), "waiting");
        assert_eq!(&*w.status, "running");
        // A non-running worker is never idle-derived.
        w.status = "done".into();
        assert!(!is_idle(&w, 100, now));
    }

    #[test]
    fn attention_maps_each_status_and_health_without_io() {
        let mut w = worker("a", "", "");
        // Running and waiting (including idle-derived waiting and a merely
        // stalled pane) are all "wait": only a diagnosed error escalates.
        assert_eq!(attention_for(&w), Attention::Wait);
        w.status = "waiting".into();
        assert_eq!(attention_for(&w), Attention::Wait);
        w.status = "running".into();
        w.idle = true; // status_label() now reads "waiting"
        assert_eq!(attention_for(&w), Attention::Wait);
        w.idle = false;
        w.health = Health::Stalled;
        assert_eq!(attention_for(&w), Attention::Wait);
        // Priority 2: a diagnosed pane error needs a human, whatever the
        // (non-pending) status.
        w.health = Health::Error("boom".into());
        assert_eq!(attention_for(&w), Attention::HumanNeeded);
        w.status = "done".into();
        assert_eq!(attention_for(&w), Attention::HumanNeeded);
        // Priority 1 beats even a health error.
        w.status = "pending".into();
        assert_eq!(attention_for(&w), Attention::ApproveNeeded);
        // Priority 3: settled done/error read the inbox (no outbox probe).
        w.health = Health::Ok;
        w.status = "done".into();
        assert_eq!(attention_for(&w), Attention::ReadInbox);
        w.status = "error".into();
        assert_eq!(attention_for(&w), Attention::ReadInbox);
        // Priority 5: every other status is nothing to do.
        for status in ["paused", "killed", "denied", "exited"] {
            w.status = status.into();
            assert_eq!(attention_for(&w), Attention::None, "{status}");
        }
        // The reported words are the wire vocabulary.
        assert_eq!(Attention::ApproveNeeded.as_str(), "approve_needed");
        assert_eq!(Attention::HumanNeeded.as_str(), "human_needed");
        assert_eq!(Attention::ReadInbox.as_str(), "read_inbox");
        assert_eq!(Attention::Wait.as_str(), "wait");
        assert_eq!(Attention::None.as_str(), "none");
    }

    #[test]
    fn idle_clock_prefers_the_pane_activity_over_the_record() {
        let mut w = worker("quiet", "", "");
        w.updated = 0; // record looks ancient
        w.last_output_secs = Some(5); // but the pane wrote 5 s ago
        assert!(!is_idle(&w, 100, 1_000));
        w.last_output_secs = Some(200);
        assert!(is_idle(&w, 100, 1_000));
    }
}
