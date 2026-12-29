use super::{is_terminal_status, tmux_for, Health, Pane};
use crate::config::Config;
use crate::registry::{can_transition, TransitionVia, TurnRecheck, Worker};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

/// How much of a worker's pane a refresh reads. Every reading is a fork.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneCheck {
    /// Nothing: the caller does not look at this worker's health.
    Skip,
    /// The tail of a pane that has gone quiet, to name what stopped it.
    Quiet,
    /// Also a busy pane now and then, for a turn that its provider keeps
    /// failing. The verdict needs several looks and can end in `error`, so it
    /// belongs to a caller that stays: a one-shot command never changes a
    /// status because of what a screen says.
    Turns,
}

/// One capture of a pane.
struct Look {
    /// The pane's activity stamp in the refresh that made the capture, and the
    /// time of that refresh.
    activity: u64,
    at: u64,
    /// Hash of the whole capture.
    screen: u64,
    /// The lines a signature is looked for in.
    tail: String,
}

/// What a thread remembers about one incarnation of a worker between two
/// refreshes. It is not left to the worker list: a record that changed is read
/// again without it, and the dashboard refreshes two lists in turn.
#[derive(Default)]
pub(crate) struct Observed {
    /// tmux id of the pane all of this is about.
    pane_id: Box<str>,
    look: Option<Look>,
    turn_failures: u32,
    turn_retry_at: Option<TurnRecheck>,
    /// Why the turn is failing, while `turn_failures` is not 0.
    failing: Option<String>,
}

/// [`Observed`] by `incarnation_key`.
pub(crate) type ObservedMap = HashMap<(Box<str>, u64, Box<str>), Observed>;

thread_local! {
    static OBSERVED: RefCell<ObservedMap> = RefCell::new(HashMap::new());
}

/// Take what the last refresh of this thread remembered.
pub(crate) fn take_observed() -> ObservedMap {
    OBSERVED.take()
}

/// Keep what this refresh learned for the next one.
pub(crate) fn keep_observed(observed: ObservedMap) {
    OBSERVED.set(observed);
}

impl Observed {
    /// Forget everything when the worker has another pane: a restore keeps the
    /// incarnation. Else drop the last capture unless the pane still shows it. The stamp counts
    /// whole seconds, so it vouches only for a capture made in a later one.
    /// `alone`: the session has one pane, so the stamp is that of the pane
    /// `capture` reads.
    pub(crate) fn begin(&mut self, pane_id: &str, pane: Option<&Pane>, alone: bool) {
        if *self.pane_id != *pane_id {
            *self = Observed {
                pane_id: pane_id.into(),
                ..Observed::default()
            };
        }
        let stamp = pane.map_or(0, |pane| pane.activity);
        self.look
            .take_if(|look| !(alone && stamp > 0 && look.activity == stamp && look.at > stamp));
    }

    /// The pane's tail and the hash of its screen, `None` when it cannot be
    /// read. One capture serves the whole refresh.
    fn look(&mut self, worker: &Worker, pane: &Pane, now: u64) -> Option<&Look> {
        if self.look.is_none() {
            let text = tmux_for(worker).capture(&worker.session, 40).ok()?;
            self.look = Some(Look {
                activity: pane.activity,
                at: now,
                screen: crate::util::fnv1a(&text),
                tail: signature_lines(&text),
            });
        }
        self.look.as_ref()
    }

    /// The pane's tail, for the health check.
    pub(crate) fn tail(&mut self, worker: &Worker, pane: &Pane, now: u64) -> Option<&str> {
        self.look(worker, pane, now).map(|look| look.tail.as_str())
    }
}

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
/// Looks at the pane at most once per backoff interval (so a healthy worker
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
    observed: &mut Observed,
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
        // `turn_failures` of an `error` record is what the record says, and a
        // worker that is reopened starts with a whole budget.
        observed.turn_failures = 0;
        observed.turn_retry_at = None;
        observed.failing = None;
        return;
    }
    worker.turn_failures = observed.turn_failures;
    worker.turn_retry_at = observed.turn_retry_at;
    // Backoff gate: look at most once per scheduled check, and say the same
    // thing until then.
    if worker.turn_retry_at.is_some_and(|check| now < check.at) {
        if let Some(reason) = observed
            .failing
            .as_ref()
            .filter(|_| worker.turn_failures > 0)
        {
            worker.health = Health::Error(reason.clone());
        }
        return;
    }
    check_turn(root, worker, observed, pane, now, cfg);
    if !is_terminal_status(&worker.status) {
        observed.turn_failures = worker.turn_failures;
        observed.turn_retry_at = worker.turn_retry_at;
    }
}

/// One due look at the pane, for [`maybe_retry_turn_failure`].
fn check_turn(
    root: &Path,
    worker: &mut Worker,
    observed: &mut Observed,
    pane: &Pane,
    now: u64,
    cfg: Option<&Config>,
) {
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
    let Some(look) = observed.look(worker, pane, now) else {
        // Cannot read the pane: try again on the normal recheck cadence.
        worker.turn_retry_at = recheck(first_screen, TURN_RECHECK_SECS);
        return;
    };
    let screen = look.screen;
    observed.failing = turn_failure_reason(&look.tail);
    match observed.failing.clone() {
        None => {
            // Recovered, or never failing: clear the budget, recheck later.
            worker.turn_failures = 0;
            worker.turn_retry_at = recheck(0, TURN_RECHECK_SECS);
        }
        Some(reason) => {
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

    fn pane(activity: u64) -> Pane {
        Pane {
            alive: true,
            activity,
            command: "omp".into(),
        }
    }

    /// Ten seconds of refreshes that each get the record as it is on disk, the
    /// way a list that a changed record or the dashboard's other list brings it.
    /// `screen` is what a capture at that second would hash to.
    fn refresh_for_ten_seconds(screen: impl Fn(u64) -> u64) -> Worker {
        let root = crate::util::TempRoot::new("turn-memory");
        crate::registry::ensure_state(&root).unwrap();
        let record = "{\"name\":\"w\",\"harness\":\"omp\",\"task\":\"x\",\"dir\":\"/tmp\",\
             \"session\":\"mx-w\",\"version\":1,\"created\":1,\"updated\":1,\"status\":\"running\",\
             \"orchestrator\":\"\",\"parent\":\"\",\"depth\":0,\"socket\":\"\"}";
        let stem = crate::util::file_stem("w");
        std::fs::write(
            crate::registry::workers_dir(&root).join(format!("{stem}.json")),
            record,
        )
        .unwrap();
        let mut observed = Observed::default();
        for now in 100..110 {
            let mut worker = crate::registry::find(&root, "w").unwrap().unwrap();
            if &*worker.status == "running" {
                observed.look = Some(Look {
                    activity: now,
                    at: now,
                    screen: screen(now),
                    tail: "turn failed: 503".to_string(),
                });
                let pane = pane(now);
                maybe_retry_turn_failure(&root, &mut worker, &mut observed, Some(&pane), now, None);
                assert!(matches!(worker.health, Health::Error(_)), "at {now}");
            }
        }
        crate::registry::find(&root, "w").unwrap().unwrap()
    }

    #[test]
    fn the_retry_budget_outlives_the_worker_list() {
        let frozen = refresh_for_ten_seconds(|_| 7);
        assert_eq!(&*frozen.status, "error");
        assert!(frozen.error_is_inferred());
        let moving = refresh_for_ten_seconds(|now| now);
        assert_eq!(&*moving.status, "running");
    }

    #[test]
    fn a_capture_is_kept_only_while_the_pane_shows_it() {
        let kept = |id, at, stamp, alone| {
            let mut observed = Observed {
                pane_id: "%1".into(),
                turn_failures: 2,
                look: Some(Look {
                    activity: 50,
                    at,
                    screen: 1,
                    tail: String::new(),
                }),
                ..Observed::default()
            };
            observed.begin(id, Some(&pane(stamp)), alone);
            assert_eq!(observed.turn_failures, if id == "%1" { 2 } else { 0 });
            observed.look.is_some()
        };
        assert!(kept("%1", 51, 50, true));
        assert!(!kept("%1", 51, 51, true), "the pane wrote since");
        assert!(
            !kept("%1", 50, 50, true),
            "it may have written later that second"
        );
        assert!(
            !kept("%1", 51, 50, false),
            "the stamp may be another pane's"
        );
        assert!(!kept("%2", 51, 50, true), "the worker was relaunched");
    }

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
