use super::{is_terminal_status, tmux_for, Health, Pane};
use crate::config::Config;
use crate::registry::{can_transition, TransitionVia, TurnRecheck, Worker};
use std::path::Path;

/// Default re-check interval for a worker whose last turn-failure check was
/// clean: how long before its pane is captured again looking for a failure.
const TURN_RECHECK_SECS: u64 = 30;

/// Cap on the exponential backoff between turn-failure re-checks, so a worker
/// is judged within seconds, never hours.
const TURN_BACKOFF_CAP_MS: u64 = 30_000;

/// How many of the last non-empty lines may carry a failure signature. A
/// composer box and its footer take about four; anything higher up is the
/// transcript, where the same words are just something the worker read or wrote.
const SIGNATURE_LINES: usize = 8;

/// The part of a capture a signature is looked for in.
pub(crate) fn signature_lines(text: &str) -> String {
    let mut lines: Vec<&str> = text
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(SIGNATURE_LINES)
        .collect();
    lines.reverse();
    lines.join("\n")
}

/// Fallbacks used when no config is loaded (the CLI paths that pass `None`).
const DEFAULT_TURN_RETRY_MAX: u32 = 3;
const DEFAULT_TURN_RETRY_BACKOFF_MS: u64 = 1000;

/// The delay before the `attempt`-th (1-based) turn-failure re-check, in
/// milliseconds: `base * 2**(attempt-1)`, saturating and clamped to `cap_ms`.
/// Pure so the cap and the doubling are unit-testable without a clock.
pub(crate) fn backoff_delay_ms(attempt: u32, base_ms: u64, cap_ms: u64) -> u64 {
    let exp = attempt.saturating_sub(1).min(16);
    let factor = 1u64 << exp;
    base_ms.saturating_mul(factor).min(cap_ms)
}

/// True once a worker has spent its whole turn-failure budget and must be
/// marked `error` instead of retried. `max == 0` disables the retry, so the
/// first sighting is already exhausted.
pub(crate) fn turn_retry_exhausted(failures: u32, max: u32) -> bool {
    failures >= max
}

/// The reason a pane's tail is a turn the provider failed (and the harness
/// will keep retrying), or `None` when the tail is not a turn failure.
///
/// `503 all providers failed` and `turn failed` are the signatures: the
/// provider is down, the harness prints the failure and tries again, and the
/// pane never goes quiet, so the stall detector never fires.
pub(crate) fn turn_failure_reason(text: &str) -> Option<String> {
    let tail = signature_lines(&crate::util::sanitize_terminal_text(text));
    let lower = tail.to_lowercase();
    if !lower.contains("turn failed") && !lower.contains("all providers failed") {
        return None;
    }
    Some(match provider_status_code(&lower) {
        Some(code) => format!("provider turn failed ({code}); every provider is failing"),
        None => "provider turn failed; every provider is failing".to_string(),
    })
}

/// The first standalone 4xx/5xx status code in an already lowercased tail, e.g.
/// the `503` in `turn failed: 503 all providers failed`. Pure and bounded.
pub(crate) fn provider_status_code(lower: &str) -> Option<&str> {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if bytes[i].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_digit())
            && (i + 3 == bytes.len() || !bytes[i + 3].is_ascii_digit())
        {
            let n = u32::from(bytes[i] - b'0') * 100
                + u32::from(bytes[i + 1] - b'0') * 10
                + u32::from(bytes[i + 2] - b'0');
            if (400..=599).contains(&n) {
                return Some(&lower[i..i + 3]);
            }
        }
        i += 1;
    }
    None
}

/// Bounded retry for a worker whose provider keeps failing a turn.
///
/// Captures the pane at most once per backoff interval (so a healthy worker
/// costs one capture per [`TURN_RECHECK_SECS`], not one per refresh). On a
/// turn failure it re-checks up to `turn_retry_max` times with exponential
/// backoff, then sets `status = "error"` and logs the reason. A clean check
/// clears the budget. Successful turns are never touched.
///
/// The words alone prove nothing: a worker that recovered still shows the old
/// failure for a while. Only a screen that has not changed since the failure
/// was first seen spends the budget; a changed one starts it again.
pub(crate) fn maybe_retry_turn_failure(
    root: &Path,
    worker: &mut Worker,
    pane: Option<&Pane>,
    now: u64,
    cfg: Option<&Config>,
) {
    let Some(pane) = pane else {
        return;
    };
    // Classification only (SPEC-01 C10): a terminal snapshot never
    // captures. A `pending` or unknown snapshot still captures and counts
    // retries below (health/retry are presentation, not the status write);
    // whether an exhausted budget may *write* `error` is judged later by
    // `can_transition(..., Refresh)` on the live record under lock.
    if !pane.alive || is_terminal_status(&worker.status) {
        return;
    }
    // Backoff gate: capture at most once per scheduled check.
    if worker.turn_retry_at.is_some_and(|check| now < check.at) {
        return;
    }
    let (max, base_ms) = cfg.map_or(
        (DEFAULT_TURN_RETRY_MAX, DEFAULT_TURN_RETRY_BACKOFF_MS),
        |c| (c.general.turn_retry_max, c.general.turn_retry_backoff_ms),
    );
    let cap_ms = TURN_BACKOFF_CAP_MS.max(base_ms);
    let first_screen = worker.turn_retry_at.map_or(0, |check| check.screen);
    let recheck = |screen: u64, delay_secs: u64| {
        Some(TurnRecheck {
            at: now.saturating_add(delay_secs),
            screen,
        })
    };
    let Ok(text) = tmux_for(worker).capture(&worker.session, 40) else {
        // Cannot read the pane: try again on the normal recheck cadence.
        worker.turn_retry_at = recheck(first_screen, TURN_RECHECK_SECS);
        return;
    };
    match turn_failure_reason(&text) {
        None => {
            // Recovered, or never failing: clear the budget, recheck later.
            worker.turn_failures = 0;
            worker.turn_retry_at = recheck(0, TURN_RECHECK_SECS);
        }
        Some(reason) => {
            let screen = crate::util::fnv1a(&text);
            if worker.turn_failures > 0 && screen != first_screen {
                worker.turn_failures = 0;
            }
            if turn_retry_exhausted(worker.turn_failures, max) {
                crate::log::error(
                    &format!("{} turn failed", worker.name),
                    &format!(
                        "giving up after {} turn-failure re-checks: {}",
                        worker.turn_failures, reason
                    ),
                );
                // Persist the terminal status through a locked re-read: a
                // concurrent `kill --forget` or respawn must not be clobbered
                // (the snapshot was loaded before this lock), and a record a
                // concurrent writer already moved out of `running|waiting`
                // is left alone. The write is judged by SPEC-01 §4 Refresh
                // on the live record under the lock, never on the snapshot:
                // `pending`, an unknown status, a terminal status and a
                // synthetic `exited` keep their status intact instead of
                // becoming `error` (the abandon log line above still
                // stands). `update` re-finds under the lock and matches
                // identity.
                let failures = worker.turn_failures.max(1);
                match crate::registry::update(root, worker, |live| {
                    if !can_transition(&live.status, "error", TransitionVia::Refresh) {
                        return false;
                    }
                    live.status = "error".into();
                    // Marks the error as mx's own guess, which the worker's
                    // own report may still replace.
                    live.turn_failures = failures;
                    live.health = Health::Error(reason);
                    live.turn_retry_at = None;
                    true
                }) {
                    Ok(Some(fresh)) => *worker = fresh,
                    // Gone, replaced, or Refresh -> `error` refused on the
                    // live record: keep the snapshot's status instead of
                    // resurrecting a stale (or illegal) error.
                    Ok(None) => worker.turn_retry_at = recheck(screen, TURN_RECHECK_SECS),
                    Err(e) => crate::log::warning("turn-failure save", &e),
                }
            } else {
                worker.turn_failures += 1;
                let delay_ms = backoff_delay_ms(worker.turn_failures, base_ms, cap_ms);
                worker.turn_retry_at = recheck(screen, delay_ms.div_ceil(1000));
                worker.health = Health::Error(reason);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{diagnose_tail, quoted_after, retry_after_secs};
    #[test]
    fn diagnose_tail_names_the_missing_command() {
        let reason = diagnose_tail("zsh:1: command not found: codex", "codex").unwrap();
        assert_eq!(reason, "the harness command `codex` is not installed");
        // The command is quoted back through display_safe, so control bytes
        // never reach the terminal.
        let dirty = diagnose_tail("command not found", "co\u{1b}dex").unwrap();
        assert!(!dirty.contains('\u{1b}'), "{dirty:?}");
    }

    #[test]
    fn diagnose_tail_reports_a_provider_connection_failure() {
        let expected = "the harness cannot reach its provider (connection refused)";
        assert_eq!(
            diagnose_tail("Error: couldn't connect to server", "omp").unwrap(),
            expected
        );
        assert_eq!(
            diagnose_tail("dial tcp: connection refused", "omp").unwrap(),
            expected
        );
    }

    #[test]
    fn diagnose_tail_reports_a_read_only_mount() {
        assert_eq!(
            diagnose_tail("write failed: Read-only file system", "omp").unwrap(),
            "the harness tried to write to a read-only file system"
        );
        assert_eq!(
            diagnose_tail("mkdir: EROFS: read-only filesystem", "omp").unwrap(),
            "the harness tried to write to a read-only file system"
        );
    }

    #[test]
    fn diagnose_tail_reports_quota_with_and_without_a_retry_after() {
        assert_eq!(
            diagnose_tail("HTTP 429 Too Many Requests", "omp").unwrap(),
            "provider quota exhausted"
        );
        assert_eq!(
            diagnose_tail("daily usage limit exceeded", "omp").unwrap(),
            "provider quota exhausted"
        );
        assert_eq!(
            diagnose_tail("429 rate limited, retry-after: 30s", "omp").unwrap(),
            "provider quota exhausted; retry after 30s"
        );
    }

    #[test]
    fn diagnose_tail_names_the_missing_model_on_a_404() {
        let tail = "unexpected status 404 Not Found: Provider error 404 \
                      {\"error\":{\"message\":\"Model 'deepseek-v4.1-flash-1017' not found\"}}";
        assert_eq!(
            diagnose_tail(tail, "codex").unwrap(),
            "model `deepseek-v4.1-flash-1017` does not exist for the provider"
        );
        // A 404 that names no quoted model is not recognised.
        assert!(diagnose_tail("404 Not Found", "codex").is_none());
    }

    #[test]
    fn diagnose_tail_ignores_a_tail_it_does_not_recognise() {
        assert!(diagnose_tail("hello from fake pane", "omp").is_none());
        assert!(diagnose_tail("", "omp").is_none());
    }

    #[test]
    fn retry_after_secs_reads_the_first_number_after_the_header() {
        assert_eq!(retry_after_secs("retry-after: 42"), Some(42));
        assert_eq!(retry_after_secs("x retry-after 7s"), Some(7));
        // No header, or no digits after it, carries no delay.
        assert_eq!(retry_after_secs("retry later"), None);
        assert_eq!(retry_after_secs("retry-after: soon"), None);
    }

    #[test]
    fn backoff_delay_ms_doubles_then_caps() {
        // 1-based attempt, base 1000ms, cap 30s: 1s, 2s, 4s, 8s, ...
        assert_eq!(backoff_delay_ms(1, 1000, 30_000), 1000);
        assert_eq!(backoff_delay_ms(2, 1000, 30_000), 2000);
        assert_eq!(backoff_delay_ms(3, 1000, 30_000), 4000);
        assert_eq!(backoff_delay_ms(4, 1000, 30_000), 8000);
        // The cap clamps the doubling instead of overflowing.
        assert_eq!(backoff_delay_ms(10, 1000, 30_000), 30_000);
        assert_eq!(backoff_delay_ms(u32::MAX, 1000, 30_000), 30_000);
        // A base above the cap is clamped to the cap on the first attempt.
        assert_eq!(backoff_delay_ms(1, 60_000, 30_000), 30_000);
        // attempt 0 is treated as the first attempt.
        assert_eq!(backoff_delay_ms(0, 1000, 30_000), 1000);
    }

    #[test]
    fn turn_retry_exhausted_only_past_the_cap() {
        assert!(!turn_retry_exhausted(0, 3));
        assert!(!turn_retry_exhausted(2, 3));
        assert!(turn_retry_exhausted(3, 3));
        assert!(turn_retry_exhausted(4, 3));
        // max 0 disables the retry: the first sighting is already exhausted.
        assert!(turn_retry_exhausted(0, 0));
    }

    #[test]
    fn turn_failure_reason_matches_the_provider_down_loop() {
        assert_eq!(
            turn_failure_reason("unharnessed turn failed: 503 all providers failed").unwrap(),
            "provider turn failed (503); every provider is failing"
        );
        // The status code is optional.
        assert_eq!(
            turn_failure_reason("turn failed, retrying").unwrap(),
            "provider turn failed; every provider is failing"
        );
        assert_eq!(
            turn_failure_reason("Error: all providers failed").unwrap(),
            "provider turn failed; every provider is failing"
        );
        // A healthy or unrelated tail is not a turn failure.
        assert!(turn_failure_reason("all tests passed").is_none());
        assert!(turn_failure_reason("").is_none());
    }

    #[test]
    fn provider_status_code_reads_only_4xx_and_5xx() {
        assert_eq!(
            provider_status_code("turn failed: 503 all providers"),
            Some("503")
        );
        assert_eq!(provider_status_code("status 429 too many"), Some("429"));
        assert_eq!(provider_status_code("status 599 weird"), Some("599"));
        // 3xx/2xx and a digit run longer than three are not status codes.
        assert_eq!(provider_status_code("redirect 302 here"), None);
        assert_eq!(provider_status_code("1000 reasons"), None);
        assert_eq!(provider_status_code("no code at all"), None);
    }

    #[test]
    fn quoted_after_reads_the_value_between_matching_quotes() {
        assert_eq!(quoted_after("model 'abc' not found", "model"), Some("abc"));
        assert_eq!(quoted_after("model \"abc\" gone", "model"), Some("abc"));
        // No opening quote, or no closing quote, yields nothing.
        assert_eq!(quoted_after("model abc not found", "model"), None);
        assert_eq!(quoted_after("model 'abc not found", "model"), None);
        // A word that is absent yields nothing.
        assert_eq!(quoted_after("nothing here", "model"), None);
    }
}
