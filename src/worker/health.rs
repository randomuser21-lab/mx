use super::{signature_lines, tmux_for, turn_failure_reason};
use crate::registry::Worker;
use crate::tmux::Tmux;
// `Health` used to be defined here; the record field owns it now
// (`registry/health.rs`), and this re-export keeps every `worker::Health`
// spelling in the tree — and `super::Health` inside `worker` — unchanged.
pub(crate) use crate::registry::Health;
// Moved with `Health`: both classify a record, so they live in `registry` and
// keep their `worker::` spelling here.
pub(crate) use crate::registry::{is_finished_status, is_terminal_status};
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
pub(crate) fn failing_tail(tmux: &Tmux, session: &str, command: &str) -> Option<String> {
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
    let tail = signature_lines(&crate::util::sanitize_terminal_text(text));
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
    if lower.lines().any(is_rate_limit_line) || lower.contains("daily usage limit exceeded") {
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

/// Whether an already lowercased line reports an HTTP 429. The number has to
/// stand alone and be named as a status: `1429 passed`, `429 tests` and
/// `http.rs:429` are ordinary output.
fn is_rate_limit_line(line: &str) -> bool {
    const CONTEXT: &[&str] = &[
        "too many requests",
        "rate limit",
        "rate-limit",
        "rate_limit",
        "quota",
        "usage limit",
        "retry-after",
    ];
    let named = CONTEXT.iter().any(|words| line.contains(words));
    let mut previous = "";
    for word in line
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '/' | '_' | '-'))
        .map(|word| word.trim_end_matches('.'))
        .filter(|word| !word.is_empty())
    {
        if word == "429"
            && (named
                || matches!(previous, "status" | "code" | "error")
                || previous.starts_with("http"))
        {
            return true;
        }
        previous = word;
    }
    false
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

/// Whether the pane names a cause the harness will not recover from. A turn
/// failure still inside its retry budget is not one: the refresh pass settles
/// it, as recovered or as `error`.
pub(crate) fn is_wedged(worker: &Worker) -> bool {
    matches!(worker.health, Health::Error(_)) && worker.turn_failures == 0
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
            model: "".into(),
            launch: crate::registry::Launch::default(),
            objective: crate::objective::slug(objective).into(),
            health: Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    #[test]
    fn only_a_reported_429_is_a_quota_error() {
        for line in [
            "1429 passed",
            "429 passed, 0 failed",
            "src/http.rs:429: status is unused",
            "took 429ms",
        ] {
            assert_eq!(diagnose_tail(line, "omp"), None, "{line}");
        }
        for line in [
            "error 429",
            "HTTP/1.1 429",
            "{\"status\":429}",
            "API Error: 429 {\"type\":\"rate_limit_error\"}",
        ] {
            assert!(diagnose_tail(line, "omp").is_some(), "{line}");
        }
    }

    #[test]
    fn a_signature_far_above_the_bottom_is_transcript() {
        let old = format!("connection refused\n{}", "more output\n\n".repeat(8));
        assert_eq!(diagnose_tail(&old, "omp"), None);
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
    fn idle_clock_prefers_the_pane_activity_over_the_record() {
        let mut w = worker("quiet", "", "");
        w.updated = 0; // record looks ancient
        w.last_output_secs = Some(5); // but the pane wrote 5 s ago
        assert!(!is_idle(&w, 100, 1_000));
        w.last_output_secs = Some(200);
        assert!(is_idle(&w, 100, 1_000));
    }
}
