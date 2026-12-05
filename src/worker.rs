use crate::backend::Backend;
use crate::config::{Config, Vars};
use crate::plugin::Plugin;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::{display_safe, project_state_dir, random_id, truncate_slug};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub struct SpawnRequest {
    pub name: String,
    pub harness: String,
    pub task: String,
    pub dir: Option<PathBuf>,
    /// OMP only: resume the previous conversation in the worker's session
    /// directory. New workers always start fresh; restart and restore resume.
    pub resume: bool,
    /// OMP only: start a new conversation instead of resuming. Used by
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
    /// the one a per-worker memory limit consumes; the streaming budget only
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

/// A request with every optional field empty: the spawn a plain CLI call
/// makes. `Default` keeps the construction sites that only set a handful of
/// fields from repeating the fifteen-field boilerplate, and a new field
/// defaults instead of breaking every call site.
impl Default for SpawnRequest {
    fn default() -> SpawnRequest {
        SpawnRequest {
            name: String::new(),
            harness: String::new(),
            task: String::new(),
            dir: None,
            resume: false,
            fresh: false,
            created: None,
            orchestrator: None,
            parent: None,
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            objective: String::new(),
            model: String::new(),
            memory_mb: None,
            pending: false,
            approve_timeout_secs: 0,
            hook_args: None,
        }
    }
}

pub struct Spawned {
    pub agent: Worker,
    pub warnings: Vec<String>,
}

pub fn generate_name() -> String {
    format!("worker-{}", random_id())
}

/// Depth derived from the `parent` links, so it stays correct even for
/// records written before `depth` existed. Takes an already listed registry:
/// a spawn lists it once and derives the session-occupant check, the
/// orchestrator and this from the same pass.
pub fn depth_in(agents: &[Worker], name: &str) -> usize {
    let mut depth = 0;
    let mut current = name.to_string();
    // Track visited names, not just self-loops: a legacy or hand-edited
    // record can form a two-node cycle and would otherwise count to the cap.
    let mut seen = std::collections::HashSet::new();
    while seen.insert(current.clone()) {
        let Some(agent) = agents.iter().find(|a| *a.name == current) else {
            break;
        };
        if agent.parent.is_empty() {
            break;
        }
        depth += 1;
        current = agent.parent.to_string();
    }
    depth
}

pub fn session_name(cfg: &Config, slug: &str) -> String {
    format!("{}{}", cfg.general.session_prefix, slug)
}

/// Resolve the tmux server a worker actually lives on. Only `open` used to do
/// this, so kill/restart/restore/send/wait looked on the current project
/// server and reported pre-migration workers as gone.
pub fn tmux_for(worker: &Worker) -> Tmux {
    Tmux::for_record(&worker.socket)
}

/// Statuses that must not be overwritten by a refresh or counted as pending.
///
/// `denied` is terminal because a refused request never starts: a `wait` that
/// counted it as pending would block for the whole timeout on a worker that
/// will never run.
pub fn is_terminal_status(status: &str) -> bool {
    matches!(status, "killed" | "done" | "error" | "paused" | "denied")
}

/// Terminal statuses plus the synthesized `exited` state.
pub fn is_finished_status(status: &str) -> bool {
    is_terminal_status(status) || status == "exited"
}

/// How long a pane may go without writing before mx calls it stalled.
///
/// 180 s is above every harness's think time on a normal turn, and below the
/// point where an orchestrator has already launched the next wave over a
/// harness that stopped making progress.
pub const STALL_AFTER_SECS: u64 = 180;

/// How long a pane must be quiet before `wait --idle` settles on it.
///
/// This is the 6 s the text-hash rule used, read from the activity stamp
/// `set_health` derives from the `#{window_activity}` column the status pass
/// already fetches, instead of a `capture-pane` fork per worker per tick.
pub const IDLE_SETTLE_SECS: u64 = 6;

/// How often the text-hash fallback samples a pane whose activity stamp is
/// unusable. The wait tick is 400 ms, so sampling every tick forked
/// `capture-pane` 2.5 times a second per worker; 2 s still puts three samples
/// inside the [`IDLE_SETTLE_SECS`] window.
const IDLE_SAMPLE: Duration = Duration::from_secs(2);

/// How long `wait` keeps waiting for a requested name that no record carries
/// before it calls the name a typo. A worker spawned by someone else while the
/// wait runs is legitimate, so the grace period is the whole difference
/// between "typo" and "slow spawn".
///
/// The seconds count is separate because the integration tests drive the
/// shipped binary and cannot import this crate's constants; they derive their
/// late-spawn delay from it instead of sleeping a number kept in sync by hand.
pub const UNKNOWN_NAME_GRACE_SECS: u64 = 2;
pub const UNKNOWN_NAME_GRACE: Duration = Duration::from_secs(UNKNOWN_NAME_GRACE_SECS);

/// Liveness of one worker's harness, derived from its pane.
///
/// Presentation only: it never writes back into `status`. A harness whose
/// provider answers 404 on every request keeps `status: "running"`, and a
/// transient 404 while a model list loads must not relabel a live worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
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
    pub fn as_str(&self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Stalled => "stalled",
            Health::Error(_) => "error",
            Health::Unknown => "unknown",
        }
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
fn set_health(worker: &mut Worker, pane: Option<&Pane>, now: u64) {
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
fn failing_tail(tmux: &dyn crate::backend::Backend, session: &str, command: &str) -> Option<String> {
    let text = tmux.capture(session, 40).ok()?;
    diagnose_tail(&text, command)
}

/// Match a pane's captured tail against the signatures mx recognises and
/// return the user-facing diagnosis, or `None` when nothing matches.
///
/// The tail is a harness's (or a provider's) text, so it is sanitized before
/// it is matched and before any of it is quoted back. `command` is the
/// harness command line, quoted back for the "not installed" case.
fn diagnose_tail(text: &str, command: &str) -> Option<String> {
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
        return Some(
            "the harness cannot reach its provider (connection refused)".to_string(),
        );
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
fn retry_after_secs(lower: &str) -> Option<u64> {
    let at = lower.find("retry-after")?;
    let rest = &lower[at + "retry-after".len()..];
    let digits: String = rest
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// The quoted value that follows `word` in an already lowercased tail, e.g.
/// the model in `Model 'deepseek-v4.1-flash-1017' not found`.
fn quoted_after<'a>(lower: &'a str, word: &str) -> Option<&'a str> {
    let rest = lower[lower.find(word)? + word.len()..].trim_start();
    let quote = rest.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let body = &rest[quote.len_utf8()..];
    Some(&body[..body.find(quote)?])
}

/// Default re-check interval for a worker whose last turn-failure check was
/// clean: how long before its pane is captured again looking for a failure.
const TURN_RECHECK_SECS: u64 = 30;

/// Cap on the exponential backoff between turn-failure re-checks, so a worker
/// is judged within seconds, never hours.
const TURN_BACKOFF_CAP_MS: u64 = 30_000;

/// Fallbacks used when no config is loaded (the CLI paths that pass `None`).
const DEFAULT_TURN_RETRY_MAX: u32 = 3;
const DEFAULT_TURN_RETRY_BACKOFF_MS: u64 = 1000;

/// The delay before the `attempt`-th (1-based) turn-failure re-check, in
/// milliseconds: `base * 2**(attempt-1)`, saturating and clamped to `cap_ms`.
/// Pure so the cap and the doubling are unit-testable without a clock.
fn backoff_delay_ms(attempt: u32, base_ms: u64, cap_ms: u64) -> u64 {
    let exp = attempt.saturating_sub(1).min(16);
    let factor = 1u64 << exp;
    base_ms.saturating_mul(factor).min(cap_ms)
}

/// True once a worker has spent its whole turn-failure budget and must be
/// marked `error` instead of retried. `max == 0` disables the retry, so the
/// first sighting is already exhausted.
fn turn_retry_exhausted(failures: u32, max: u32) -> bool {
    failures >= max
}

/// The reason a pane's tail is a turn the provider failed (and the harness
/// will keep retrying), or `None` when the tail is not a turn failure.
///
/// `503 all providers failed` and `turn failed` are the signatures: the
/// provider is down, the harness prints the failure and tries again, and the
/// pane never goes quiet, so the stall detector never fires.
fn turn_failure_reason(text: &str) -> Option<String> {
    let tail = crate::util::sanitize_terminal_text(text);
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
fn provider_status_code(lower: &str) -> Option<&str> {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if bytes[i].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
            && bytes[i + 2].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_digit())
            && (i + 3 == bytes.len() || !bytes[i + 3].is_ascii_digit())
        {
            let n = (bytes[i] - b'0') as u32 * 100
                + (bytes[i + 1] - b'0') as u32 * 10
                + (bytes[i + 2] - b'0') as u32;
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
fn maybe_retry_turn_failure(
    root: &Path,
    worker: &mut Worker,
    pane: Option<&Pane>,
    now: u64,
    cfg: Option<&Config>,
) {
    let Some(pane) = pane else {
        return;
    };
    // Only a live, non-terminal worker can be wedged retrying a turn.
    if !pane.alive || is_terminal_status(&worker.status) {
        return;
    }
    // Backoff gate: capture at most once per scheduled check.
    if worker.turn_retry_at.is_some_and(|at| now < at) {
        return;
    }
    let (max, base_ms) = cfg
        .map(|c| (c.general.turn_retry_max, c.general.turn_retry_backoff_ms))
        .unwrap_or((DEFAULT_TURN_RETRY_MAX, DEFAULT_TURN_RETRY_BACKOFF_MS));
    let cap_ms = TURN_BACKOFF_CAP_MS.max(base_ms);
    let text = match tmux_for(worker).capture(&worker.session, 40) {
        Ok(text) => text,
        Err(_) => {
            // Cannot read the pane: try again on the normal recheck cadence.
            worker.turn_retry_at = Some(now.saturating_add(TURN_RECHECK_SECS));
            return;
        }
    };
    match turn_failure_reason(&text) {
        None => {
            // Recovered, or never failing: clear the budget, recheck later.
            worker.turn_failures = 0;
            worker.turn_retry_at = Some(now.saturating_add(TURN_RECHECK_SECS));
        }
        Some(reason) => {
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
                // concurrent writer already moved to a terminal state is left
                // alone. `update` re-finds under the lock and matches identity.
                match crate::registry::update(root, worker, |live| {
                    if is_terminal_status(&live.status) {
                        return false;
                    }
                    live.status = "error".into();
                    live.health = Health::Error(reason);
                    live.turn_retry_at = None;
                    true
                }) {
                    Ok(Some(fresh)) => *worker = fresh,
                    // Gone, replaced, or already terminal: keep the snapshot
                    // truthful instead of resurrecting a stale error.
                    Ok(None) => {}
                    Err(e) => crate::log::warning("turn-failure save", &e),
                }
            } else {
                worker.turn_failures += 1;
                let delay_ms = backoff_delay_ms(worker.turn_failures, base_ms, cap_ms);
                worker.turn_retry_at = Some(now.saturating_add(delay_ms.div_ceil(1000)));
                worker.health = Health::Error(reason);
            }
        }
    }
}

/// The `statuses:` note for a worker that is not idle: `(stalled 320s)` when
/// the pane has been quiet past the threshold, `(error)` when its tail names a
/// cause. The status word itself is untouched, and the reason is not repeated
/// here: the `errors:` clause carries it once per worker instead of twice.
fn health_note(worker: &Worker) -> String {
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
fn activity_age_secs(worker: &Worker, now: u64) -> u64 {
    worker
        .last_output_secs
        .unwrap_or_else(|| now.saturating_sub(worker.updated))
}

/// Whether a `running` worker has been quiet past `idle_timeout_secs` and so
/// should be surfaced as waiting. Pure so the derivation is unit-testable; 0
/// disables the check and keeps every worker as it is.
fn is_idle(worker: &Worker, idle_timeout_secs: u64, now: u64) -> bool {
    idle_timeout_secs > 0
        && &*worker.status == "running"
        && activity_age_secs(worker, now) >= idle_timeout_secs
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

/// Session slugs must stay unique after truncation, otherwise two distinct
/// agent names silently map to the same tmux session.
pub fn session_slug(name: &str, max: usize) -> String {
    let slug = truncate_slug(name, max);
    let plain = crate::util::slugify(name);
    // Two collisions exist. Truncation is the obvious one. The other is a
    // name that slugify cannot represent at all: it falls back to the
    // literal "worker", so "日本" and "中国" would share one tmux
    // session. Hash only in that degenerate case, never for an accent that
    // folds cleanly ("café" must keep the session "mx-cafe" it has always
    // had, or a restart would orphan its OMP conversation directory).
    let degenerate = plain == "worker" && !name.eq_ignore_ascii_case("worker");
    if degenerate || slug.chars().count() < plain.chars().count() {
        let hash = crate::util::fnv1a(name) as u32;
        format!("{}-{:04x}", slug, (hash >> 16) as u16)
    } else {
        slug
    }
}

/// Reject a worker name that cannot become a record and a tmux session.
///
/// Split out of `spawn` so a team can be checked in full before any of it is
/// created: a name that fails here must fail before the first tmux session
/// exists, because a session cannot be rolled back.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("worker name cannot be empty".to_string());
    }
    if name.chars().count() > 48 {
        return Err("worker name is too long (max 48 characters)".to_string());
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | ':' | '/' | '@')))
    {
        return Err(format!(
            "invalid character `{}` in worker name; use letters, digits, space, _ - . : / @",
            bad.escape_default()
        ));
    }
    Ok(())
}

/// The error every surface gives for a worker name with no record. One
/// helper keeps `restart`, `kill` and `send_as` from drifting apart.
fn unknown_worker_error(name: &str) -> String {
    format!("worker `{}` does not exist", display_safe(name, false))
}

/// The error `wait` gives for requested names that never resolved.
fn unknown_wait_error(unknown: &[String]) -> String {
    format!(
        "unknown worker `{}`",
        unknown
            .iter()
            .map(|n| display_safe(n, false))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The worker driving this process, resolved without trusting its environment.
///
/// A worker can unset `MX_AGENT`, `MX_WORKER`, `TMUX_PANE` and
/// `MX_TMUX_SOCKET`; an unset identity used to look like the orchestrator and
/// lift every tool gate. The tmux pane is the durable link: the harness runs on
/// a pty, and `/proc/self/stat` still names that pty after every variable is
/// gone. So the controlling tty is looked up across the tmux servers of this
/// user, then its session is matched against a record.
///
/// The environment is only a fallback for a process with no controlling tty
/// (a pipe, a non-Linux host): there the pane cannot be identified at all.
/// `None` means "the orchestrator, or a plain terminal": not a worker.
pub fn caller_identity(root: &Path) -> Option<String> {
    if let Some(name) = caller_from_pane_or_tty(root) {
        return Some(name);
    }
    if controlling_tty().is_some() {
        return None;
    }
    env_nonempty("MX_AGENT").or_else(|| env_nonempty("MX_WORKER"))
}

fn env_nonempty(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn caller_from_pane_or_tty(root: &Path) -> Option<String> {
    // Fast path: the session the caller already names, verified against a
    // record so a spoofed pane or socket cannot invent an identity.
    if let (Some(socket), Some(pane)) = (env_nonempty("MX_TMUX_SOCKET"), env_nonempty("TMUX_PANE"))
    {
        if let Some(session) = Tmux::new(&socket).display_message(&pane, "#{session_name}") {
            if let Some(name) = worker_for_session(root, &session) {
                return Some(name);
            }
        }
    }
    let tty = controlling_tty()?;
    let dir = crate::util::socket_dir()?;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let Some(socket) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(panes) = Tmux::new(&socket).pane_ttys() else {
            continue;
        };
        for (pane_tty, session) in panes {
            if pane_tty == tty {
                if let Some(name) = worker_for_session(root, &session) {
                    return Some(name);
                }
            }
        }
    }
    None
}

fn worker_for_session(root: &Path, session: &str) -> Option<String> {
    crate::registry::list(root)
        .ok()?
        .into_iter()
        .find(|w| *w.session == *session)
        .map(|w| w.name.to_string())
}

/// The pty this process is attached to, from `/proc/self/stat`.
///
/// Field 7 is the controlling terminal's device number in Linux `dev_t`
/// encoding. Only a Unix98 pty (`/dev/pts/N`, major 136) can be a tmux pane;
/// a process with no controlling terminal reports 0.
fn controlling_tty() -> Option<String> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The comm field is parenthesised and may contain spaces or `)`, so the
    // fields after it start only at the last `) `.
    let rest = stat.rsplit_once(") ")?.1;
    let tty_nr: u32 = rest.split_whitespace().nth(4)?.parse().ok()?;
    if tty_nr == 0 {
        return None;
    }
    let major = (tty_nr >> 8) & 0xfff;
    let minor = (tty_nr & 0xff) | ((tty_nr >> 12) & 0xfff00);
    if major == 136 {
        Some(format!("/dev/pts/{minor}"))
    } else {
        None
    }
}

/// Work out the parent of a worker that did not name one explicitly.
///
/// `Some("")` is an explicit root: restore and restart pass the saved parent
/// verbatim, and falling back to the environment there turned a root record
/// into a child of the restoring worker, creating a cycle. Only an absent
/// parent means "infer it from the environment".
pub fn infer_parent(requested: Option<&str>) -> String {
    match requested {
        Some(p) => p.trim().to_string(),
        // MX_AGENT is the harness-facing identity and can disappear inside a
        // harness subagent. MX_WORKER is set by mx for exactly that case and
        // remains stable, so a grandchild stays under the worker that
        // actually spawned it instead of being reparented to the root.
        None => env::var("MX_AGENT")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .or_else(|| env::var("MX_WORKER").ok().filter(|p| !p.trim().is_empty()))
            .unwrap_or_default(),
    }
}

/// Turn a pane shell's "command not found" into the mx-level error a user can
/// act on. The raw text names a shell and a line number; it does not name the
/// harness that was resolved or the harnesses that are installed.
fn missing_harness_hint(
    error: &str,
    harness: &crate::config::Harness,
    available: &[String],
) -> Option<String> {
    if !error.contains("command not found") {
        return None;
    }
    let binary = harness.command.split_whitespace().next()?;
    let binary = binary.trim_matches('"').trim_matches('\'');
    if binary.is_empty() || !error.contains(binary) {
        return None;
    }
    let available = if available.is_empty() {
        "none configured".to_string()
    } else {
        available.join(", ")
    };
    Some(format!(
        "harness `{}` is not installed: `{}` was not found on PATH (available: {}); install it or pass --harness",
        display_safe(&harness.name, false),
        display_safe(binary, false),
        display_safe(&available, false)
    ))
}

/// Resolve and canonicalise a working directory a worker will run in.
///
/// Shared by `spawn` and `spawn_team` so a missing or unresolvable directory
/// is reported the same way whether one worker or a whole team asked for it.
fn resolve_working_dir(dir: PathBuf) -> Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err(format!(
            "working directory does not exist: {}",
            display_safe(&dir.display().to_string(), false)
        ));
    }
    dir.canonicalize().map_err(|e| {
        format!(
            "cannot resolve working directory: {}",
            display_safe(&e.to_string(), false)
        )
    })
}

/// Resolve the harness and reject a model request it cannot carry on its
/// command line.
fn resolve_harness<'a>(
    cfg: &'a Config,
    name: &str,
    model: &str,
) -> Result<&'a crate::config::Harness, String> {
    let harness = cfg.harness(name).ok_or_else(|| {
        format!(
            "unknown harness `{}` (available: {})",
            display_safe(name, false),
            cfg.harnesses
                .iter()
                .map(|h| display_safe(&h.name, false))
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    if !model.trim().is_empty() && harness.model_args.is_empty() {
        return Err(format!(
            "harness `{}` takes no model on its command line; add model_args = [\"--model\", \"{{model}}\"] to its [harnesses.{}] table, or drop --model",
            display_safe(&harness.name, false),
            display_safe(&harness.name, false)
        ));
    }
    Ok(harness)
}

/// Resolve the durable Prime identity carried by the request.
///
/// A record can outlive its transcript (user cleanup, a different agent dir,
/// or a daemon-only fixture). Probe the path, but keep the identity: the file
/// may be materialized between this check and the daemon open. `restore` is
/// the one path that erases identity after a reboot.
fn prime_state(request: &SpawnRequest, is_prime: bool) -> (Option<PathBuf>, Option<String>, bool) {
    let prime_missing = is_prime
        && request
            .prime_session_file
            .as_ref()
            .is_some_and(|file| !file.is_file());
    let prime_session_file = if is_prime && !prime_missing {
        request.prime_session_file.clone()
    } else {
        None
    };
    let prime_session_id = if is_prime && !prime_missing {
        request.prime_session_id.clone()
    } else {
        None
    };
    let prime_resume = is_prime && prime_session_file.is_some() && !request.fresh && !prime_missing;
    (prime_session_file, prime_session_id, prime_resume)
}

/// Resolve the orchestrator, parent and depth for this spawn, enforcing the
/// nesting limit. Returns `(orchestrator, parent, depth)`.
fn resolve_lineage(
    cfg: &Config,
    tmux: &dyn crate::backend::Backend,
    request: &SpawnRequest,
    name: &str,
    existing: &[Worker],
) -> Result<(String, String, usize), String> {
    let orchestrator = request
        .orchestrator
        .clone()
        .filter(|o| !o.trim().is_empty())
        .unwrap_or_else(|| orchestrator_session_among(cfg, tmux, existing));
    let parent = request_parent(request, name);
    // Depth is only meaningful for agents spawned by another agent; a direct
    // spawn from the orchestrator is depth 0.
    let depth = if parent.is_empty() {
        0
    } else {
        depth_in(existing, &parent) + 1
    };
    if depth > cfg.general.max_depth {
        return Err(format!(
            "worker nesting limit reached (max_depth = {}); ask the orchestrator to spawn this task",
            cfg.general.max_depth
        ));
    }
    Ok((orchestrator, parent, depth))
}

/// Resolve the tool policy for this worker.
///
/// A worker may only narrow the tool policy it inherits. An orchestrator has
/// no parent record, so it starts unrestricted.
fn resolve_tools(
    root: &Path,
    requested: Option<&str>,
    parent: &str,
) -> Result<crate::policy::ToolPolicy, String> {
    let inherited_tools = inherited_tools(root, parent)?;
    Ok(match requested {
        Some(spec) => {
            let requested = crate::policy::ToolPolicy::parse(spec)?;
            if !requested.is_subset_of(&inherited_tools) {
                return Err(format!(
                    "tool policy `{}` widens what this worker's parent allows (allowed: {})",
                    display_safe(spec.trim(), false),
                    display_safe(&inherited_tools.describe(), false)
                ));
            }
            requested
        }
        None => inherited_tools,
    })
}

/// Resolve the objective slug and its document.
///
/// The objective is a slug in the record and a document in the brief. Read it
/// once here: `config::brief` is a pure function, and the file may not exist
/// yet when a parent names an objective it has not written down.
fn resolve_objective(root: &Path, objective: &str) -> (String, String) {
    let objective_slug = crate::objective::slug(objective);
    let objective_slug = if objective.trim().is_empty() {
        String::new()
    } else {
        objective_slug
    };
    let objective_doc = if objective_slug.is_empty() {
        String::new()
    } else {
        crate::objective::read(root, &objective_slug).unwrap_or_default()
    };
    (objective_slug, objective_doc)
}

/// Build the brief text injected into the worker's environment and prompt.
#[allow(clippy::too_many_arguments)]
fn build_brief(
    cfg: &Config,
    name: &str,
    task: &str,
    dir: &Path,
    session: &str,
    orchestrator: &str,
    parent: &str,
    root: &Path,
    objective_slug: &str,
    objective_doc: &str,
    mx_tools: &crate::policy::ToolPolicy,
) -> String {
    if !cfg.general.brief {
        return String::new();
    }
    let base = crate::config::brief(
        &Vars {
            name,
            task,
            dir: dir.to_str().unwrap_or(""),
            session,
            orchestrator,
            parent,
            root: root.to_str().unwrap_or(""),
            brief: "",
            model: "",
            mcp_args: &[],
            prime_session_file: "",
            prime_session_id: "",
            home: "",
            uid: "",
            runtime: "",
            objective: objective_slug,
            objective_text: objective_doc,
        },
        // The worker's own policy: a restricted worker must not read an
        // inventory of tools its next call is refused.
        mx_tools,
    );
    if cfg.general.brief_extra.trim().is_empty() {
        base
    } else {
        format!(
            "{}\nAdditional project instructions:\n{}\n",
            base,
            cfg.general.brief_extra.trim()
        )
    }
}

/// Build the environment list handed to `tmux new-session`. The order is the
/// contract the fake-tmux tests pin.
#[allow(clippy::too_many_arguments)]
fn build_envs(
    name: &str,
    session: &str,
    orchestrator: &str,
    root: &Path,
    parent: &str,
    depth: usize,
    brief_text: &str,
    socket: &str,
    mx_tools: &crate::policy::ToolPolicy,
) -> Vec<(String, String)> {
    vec![
        ("MX_AGENT".to_string(), name.to_string()),
        // The OMP extension runs in-process and can lose MX_AGENT when the
        // harness starts a child session; MX_WORKER gives it a stable name.
        ("MX_WORKER".to_string(), name.to_string()),
        ("MX_AGENT_SESSION".to_string(), session.to_string()),
        ("MX_ORCHESTRATOR".to_string(), orchestrator.to_string()),
        ("MX_PROJECT".to_string(), root.display().to_string()),
        ("MX_PARENT".to_string(), parent.to_string()),
        ("MX_DEPTH".to_string(), depth.to_string()),
        // Only the OMP extension consumes this: it appends the brief through
        // before_agent_start, which keeps .omp/APPEND_SYSTEM.md visible.
        ("MX_BRIEF".to_string(), brief_text.to_string()),
        (
            "MX_BIN".to_string(),
            crate::mcpconfig::mx_binary().display().to_string(),
        ),
        // Keep nested mx calls on the same tmux server as their parent.
        ("MX_TMUX_SOCKET".to_string(), socket.to_string()),
        // The MCP server and the native extensions refuse tools outside this
        // policy, even when a harness passes its own environment through.
        ("MX_TOOLS".to_string(), mx_tools.spec()),
    ]
}

/// Build the worker record written to the registry before the session exists.
#[allow(clippy::too_many_arguments)]
fn build_record(
    request: &SpawnRequest,
    name: &str,
    harness_name: &str,
    task: &str,
    dir: &Path,
    session: &str,
    orchestrator: &str,
    parent: &str,
    depth: usize,
    socket: &str,
    prime_session_file: Option<PathBuf>,
    prime_session_id: Option<String>,
    mx_tools: &crate::policy::ToolPolicy,
    objective_slug: &str,
    now: u64,
) -> Worker {
    // A freshly restarted harness needs the user (or a new prompt); the old
    // `done` status must not survive the restart.
    let status = if task.is_empty() {
        "waiting"
    } else {
        "running"
    };
    Worker {
        name: name.into(),
        harness: harness_name.into(),
        task: task.into(),
        dir: dir.into(),
        session: session.into(),
        created: request.created.unwrap_or(now),
        updated: now,
        status: status.into(),
        orchestrator: orchestrator.into(),
        parent: parent.into(),
        depth,
        socket: socket.into(),
        prime_session_file: prime_session_file.map(Box::from),
        prime_session_id: prime_session_id.map(Box::from),
        mx_tools: if mx_tools.is_unrestricted() {
            None
        } else {
            Some(mx_tools.names().iter().map(|n| n.to_string()).collect())
        },
        objective: objective_slug.into(),
        model: request.model.trim().into(),
        // Not in the record: a freshly spawned worker has not been judged yet.
        health: Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    }
}

/// Create the session for a record that is already saved.
///
/// The caller must have written the record and released the registry lock: the
/// launch below starts the harness process and can block for seconds, and the
/// flock must not cover it. A launch that fails leaves no record, no session
/// and nothing left behind.
#[allow(clippy::too_many_arguments)]
fn start_session(
    root: &Path,
    cfg: &Config,
    tmux: &dyn crate::backend::Backend,
    harness: &crate::config::Harness,
    session: &str,
    dir: &Path,
    command: &str,
    envs: &[(String, String)],
    agent: &Worker,
) -> Result<(), String> {
    if let Err(e) = tmux.new_session(session, dir.to_str().unwrap_or(""), command, envs) {
        let _ = crate::registry::remove(root, &agent.name);
        // A pane shell reports a missing binary as "command not found: claude",
        // which names neither the harness nor what is installed. Turn that one
        // case into the mx-level error `mx doctor` already knows how to state.
        let available: Vec<String> = cfg.enabled_harnesses().map(|h| h.name.clone()).collect();
        let detail = missing_harness_hint(&e, harness, &available)
            .unwrap_or_else(|| format!("cannot create tmux session: {}", display_safe(&e, false)));
        return Err(detail);
    }
    // The record was written before the lock was released, so a concurrent
    // `kill` may have removed it while the session was starting. A session no
    // record tracks is worse than a failed spawn: close it and say so.
    match crate::registry::find(root, &agent.name) {
        // A registry read error says nothing about the record: keep the session.
        Err(_) => {}
        Ok(Some(current))
            if current.created == agent.created && current.session == agent.session => {}
        Ok(_) => {
            let _ = tmux.kill_session(session);
            return Err(format!(
                "worker `{}` was removed while it was starting",
                display_safe(&agent.name, false)
            ));
        }
    }
    Ok(())
}

/// Apply the post-session touches and collect their warnings.
///
/// This adds the status hint, binds the return key, and — for a harness whose
/// CLI refuses a positional prompt — types the task into the pane. The task is
/// skipped on a resume: the saved conversation already contains the original
/// task, and typing it again would duplicate it.
#[allow(clippy::too_many_arguments)]
fn post_session_warnings(
    cfg: &Config,
    tmux: &Tmux,
    session: &str,
    orchestrator: &str,
    kind: crate::harness::HarnessKind,
    task: &str,
    resume: bool,
    fresh: bool,
    brief_text: &str,
    harness_name: &str,
) -> Vec<String> {
    let mut warnings = Vec::new();
    // The status hint, the prefix return-key binding and (for free-pi) extended
    // keys are independent session options, so they ride one chained tmux
    // invocation instead of three forks. The hint and extended keys are
    // best-effort; only a failed return-key binding is worth a warning.
    let hint = if cfg.general.status_hint {
        Some(if orchestrator.is_empty() {
            "  mx | harness session".to_string()
        } else if cfg.general.return_key.trim().is_empty() {
            format!("  mx | return: {}", orchestrator)
        } else {
            format!(
                "  mx | prefix {} returns to {}",
                cfg.general.return_key.trim(),
                orchestrator
            )
        })
    } else {
        None
    };
    let return_key = (!orchestrator.is_empty() && !cfg.general.return_key.trim().is_empty())
        .then(|| (cfg.general.return_key.trim(), orchestrator));
    let extended_keys = kind == crate::harness::HarnessKind::Freepi;
    if let Err(e) = tmux.configure_session(session, hint.as_deref(), return_key, extended_keys) {
        warnings.push(format!(
            "could not bind tmux return key: {}",
            display_safe(&e, false)
        ));
    }
    // A harness whose CLI refuses a positional prompt gets its task typed into
    // the pane instead. Skipped on a resume: the saved conversation already
    // contains the original task, and typing it again would duplicate it.
    if kind.task_delivery() == crate::harness::TaskDelivery::Keys
        && !task.is_empty()
        && (!(resume && !fresh) || kind.retypes_task_on_resume())
    {
        let text = if brief_text.trim().is_empty() {
            task.to_string()
        } else {
            format!("{}\n\nYour first task:\n{}", brief_text.trim_end(), task)
        };
        match deliver_task_by_keys(tmux, session, &text, kind) {
            Ok(mut notes) => warnings.append(&mut notes),
            Err(e) => warnings.push(format!(
                "could not type the task into `{}`: {}",
                display_safe(harness_name, false),
                display_safe(&e, false)
            )),
        }
    }
    warnings
}

/// Record a freshly discovered Prime session identity into the live record.
///
/// Prime discovery polls the daemon for up to ten seconds, so the caller must
/// have released the registry flock before calling this. Returns `Ok(Some)`
/// when the spawn should return early with the (possibly updated) record, and
/// `Ok(None)` to fall through with any warnings appended.
fn record_prime_identity(
    root: &Path,
    harness: &crate::config::Harness,
    agent: &Worker,
    is_prime: bool,
    warnings: &mut Vec<String>,
) -> Result<Option<Spawned>, String> {
    if !is_prime || agent.prime_session_id.is_some() {
        return Ok(None);
    }
    let (identity, warning) = discover_prime_identity(root, harness, agent);
    if let Some(warning) = warning {
        warnings.push(warning);
    }
    let (session_file, session_id) = match identity {
        Some(identity) => identity,
        None => return Ok(None),
    };
    let mut updated = agent.clone();
    updated.prime_session_file = Some(session_file.into());
    updated.prime_session_id = Some(session_id.into());
    // The lock was released for discovery, so a concurrent kill may have
    // removed the record. Merge into the live record instead of resurrecting
    // it, and never assign this spawn's identity to a different incarnation
    // that reused the name.
    let _lock = crate::registry::lock(root)?;
    match crate::registry::find(root, &updated.name)? {
        Some(mut current)
            if current.created == updated.created
                && current.session == updated.session
                && !is_terminal_status(&current.status) =>
        {
            if current.prime_session_id.is_some() {
                return Ok(Some(Spawned {
                    agent: current,
                    warnings: std::mem::take(warnings),
                }));
            }
            current.prime_session_file = updated.prime_session_file;
            current.prime_session_id = updated.prime_session_id;
            match crate::registry::save(root, &current) {
                Ok(()) => {
                    return Ok(Some(Spawned {
                        agent: current,
                        warnings: std::mem::take(warnings),
                    }))
                }
                Err(e) => warnings.push(format!(
                    "could not persist Prime session identity for `{}`: {}",
                    display_safe(&current.name, false),
                    display_safe(&e, false)
                )),
            }
        }
        Some(_) => warnings.push(format!(
            "`{}` was replaced before its Prime identity could be recorded",
            display_safe(&updated.name, false)
        )),
        None => warnings.push(format!(
            "`{}` was removed before its Prime identity could be recorded",
            display_safe(&updated.name, false)
        )),
    }
    Ok(None)
}

/// The parent a request records, with a self-reference normalized to none.
///
/// Both the spawn body and the spawn hook need it, and the hook runs before
/// the registry lock, so the rule lives here instead of twice.
fn request_parent(request: &SpawnRequest, name: &str) -> String {
    let parent = infer_parent(request.parent.as_deref());
    if parent == name {
        String::new()
    } else {
        parent
    }
}

/// The plugin named after a worker's harness, when it declares `hook`.
///
/// A plugin attaches to a worker through the harness name, the same rule the
/// `mcp` and `install` hooks use: a plugin called `omp` is the plugin of every
/// worker launched with the `omp` harness.
fn harness_hook<'a, F>(cfg: &'a Config, harness: &str, declared: F) -> Option<&'a Plugin>
where
    F: Fn(&crate::plugin::Hooks) -> bool,
{
    cfg.plugins
        .get(harness)
        .filter(|p| p.enabled && declared(&p.hooks))
}

/// One `{"schema":1,"hook":NAME,"ctx":{...}}` request line.
pub(crate) fn hook_request(hook: &str, ctx: &crate::harness::HarnessCtx) -> String {
    let mut out = String::with_capacity(192);
    out.push_str("{\"schema\":1,\"hook\":");
    out.push_str(&crate::registry::json_string(hook));
    out.push_str(",\"ctx\":{\"worker\":");
    out.push_str(&crate::registry::json_string(ctx.worker));
    out.push_str(",\"parent\":");
    out.push_str(&crate::registry::json_string(ctx.parent));
    out.push_str(",\"root\":");
    out.push_str(&crate::registry::json_string(&ctx.root.display().to_string()));
    out.push_str(",\"dir\":");
    out.push_str(&crate::registry::json_string(&ctx.dir.display().to_string()));
    out.push_str(",\"socket\":");
    out.push_str(&crate::registry::json_string(ctx.socket));
    out.push_str(",\"session\":");
    out.push_str(&crate::registry::json_string(ctx.session));
    out.push_str(",\"resume\":");
    out.push_str(if ctx.resume { "true" } else { "false" });
    out.push_str(",\"fresh\":");
    out.push_str(if ctx.fresh { "true" } else { "false" });
    out.push_str("}}");
    out
}

/// Cap on the bytes one hook response may occupy.
const HOOK_MAX_LINE: u64 = 64 << 10;
/// How long a hook may take before it is killed.
const HOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// Run a hook argv: one JSON request line on stdin, one JSON line on stdout.
///
/// stdin is closed after the request so a hook that reads to EOF is not left
/// waiting, and stderr is not read because the protocol carries the error. A
/// hook that has not finished within [`HOOK_TIMEOUT`] is killed, so a wedged
/// plugin cannot stall a spawn or a status pass. The exit code comes back with
/// stdout: `hooks.status` is its exit code.
///
/// Shared with `mx doctor`, whose hook gets an empty request line.
pub(crate) fn run_hook_line(
    argv: &[String],
    request: &str,
    cwd: &Path,
) -> Result<(Option<i32>, String), String> {
    use std::io::{BufRead, BufReader, Read, Write};
    let shown = display_safe(&argv[0], false);
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run hook `{}`: {}", shown, e))?;
    child
        .stdin
        .as_mut()
        .expect("stdin is piped")
        .write_all(request.as_bytes())
        .map_err(|e| {
            // Reap the child so a write error (EPIPE) does not leave a zombie.
            let _ = child.kill();
            let _ = child.wait();
            format!("cannot feed hook `{}`: {}", shown, e)
        })?;
    // Close stdin: a hook that reads until EOF would otherwise wait forever.
    drop(child.stdin.take());
    let stdout = child.stdout.take().expect("stdout is piped");
    // The reader sends the line over a channel so the wait is bounded: a hook
    // that exits while a grandchild holds stdout open would otherwise block
    // `join` forever, past the timeout.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout.take(HOOK_MAX_LINE)).read_line(&mut line);
        let _ = tx.send(line);
    });
    let deadline = std::time::Instant::now() + HOOK_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // The child is gone; give the reader the rest of the budget to
                // hand over what it read, then move on.
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let line = rx.recv_timeout(remaining).unwrap_or_default();
                return Ok((status.code(), line));
            }
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "hook `{}` did not answer within {}s",
                    shown,
                    HOOK_TIMEOUT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("cannot wait for hook `{}`: {}", shown, e)),
        }
    }
}

/// Run a hook argv with inherited stdio, bounded by [`HOOK_TIMEOUT`].
///
/// The install hook has no stdin/stdout contract: its output is for the user,
/// so stdio is inherited rather than captured. A hook that outlives the
/// timeout is killed and reaped, so a wedged install hook cannot hang
/// `mx install`.
pub(crate) fn run_hook_inherit(argv: &[String], cwd: &Path) -> Result<(), String> {
    let shown = display_safe(&argv[0], false);
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        .spawn()
        .map_err(|e| format!("cannot run hook `{}`: {}", shown, e))?;
    let deadline = std::time::Instant::now() + HOOK_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!(
                    "hook `{}` exited with {}",
                    shown,
                    status
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "no code".into())
                ));
            }
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "hook `{}` did not answer within {}s",
                    shown,
                    HOOK_TIMEOUT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("cannot wait for hook `{}`: {}", shown, e)),
        }
    }
}

/// Parse one hook reply line: `{"ok":true,"args":[…]}` yields the args,
/// `{"ok":false,"error":…}` is the plugin refusing, anything else is an error.
///
/// Shared by every hook that answers with an argv (`spawn`, `mcp`) so the two
/// cannot drift apart.
pub(crate) fn parse_hook_args(line: &str, hook: &str, plugin: &str) -> Result<Vec<String>, String> {
    let value = crate::registry::Json::parse(line.trim())
        .map_err(|e| format!("{} hook `{}`: invalid response: {}", hook, plugin, e))?;
    let fields = value
        .as_object()
        .ok_or_else(|| format!("{} hook `{}`: response is not an object", hook, plugin))?;
    let field = |key: &str| fields.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    match field("ok").and_then(|v| v.as_bool()) {
        // A hook that only approves the base wiring may omit `args`: that is an
        // empty addition. A present but malformed `args` is an error.
        Some(true) => match field("args") {
            None => Ok(Vec::new()),
            Some(v) => v.as_array_strings().ok_or_else(|| {
                format!("{} hook `{}`: `args` is not a string array", hook, plugin)
            }),
        },
        Some(false) => Err(field("error")
            .and_then(|v| v.as_str())
            .unwrap_or("the plugin refused")
            .to_string()),
        None => Err(format!("{} hook `{}`: response has no `ok`", hook, plugin)),
    }
}

/// `hooks.spawn`: the argv the harness must be launched with.
///
/// The plugin answers one JSON line; `ok:false` is the plugin refusing the
/// spawn, and any other answer is an error naming the plugin.
fn spawn_hook_args(p: &Plugin, ctx: &crate::harness::HarnessCtx) -> Result<Vec<String>, String> {
    let argv = p.hooks.spawn.as_ref().expect("caller checked for the hook");
    let shown = display_safe(&p.name, false);
    let (code, line) = run_hook_line(argv, &hook_request("spawn", ctx), ctx.root)
        .map_err(|e| format!("spawn hook `{}`: {}", shown, e))?;
    if code != Some(0) {
        return Err(format!(
            "spawn hook `{}` exited with {}",
            shown,
            code.map(|c| c.to_string())
                .unwrap_or_else(|| "no code".into())
        ));
    }
    parse_hook_args(line.trim(), "spawn", &p.name)
}

/// The spawn hook's argv for one request, or `None` when no plugin named after
/// the harness declares `[hooks.spawn]`.
///
/// Called before the registry lock is taken: the hook is an external process
/// and must never run inside the spawn transaction. An unknown harness keeps
/// the error the spawn body raises for it, so the hook stays silent here.
/// Whether a spawn hook would run for this request. `spawn_hook_args_for`
/// resolves the same harness; `spawn` asks here so the cheap validation can
/// reject a doomed request before the hook's side effects happen.
fn spawn_hook_declared(cfg: &Config, request: &SpawnRequest) -> bool {
    match resolve_harness(cfg, &request.harness, &request.model) {
        Ok(harness) => harness_hook(cfg, &harness.name, |h| h.spawn.is_some()).is_some(),
        Err(_) => false,
    }
}

fn spawn_hook_args_for(
    cfg: &Config,
    root: &Path,
    socket: &str,
    request: &SpawnRequest,
) -> Result<Option<Vec<String>>, String> {
    let name = request.name.trim();
    // An invalid name keeps the error the spawn body raises for it.
    if check_name(name).is_err() {
        return Ok(None);
    }
    let Some(harness) = resolve_harness(cfg, &request.harness, &request.model).ok() else {
        return Ok(None);
    };
    let Some(plugin) = harness_hook(cfg, &harness.name, |h| h.spawn.is_some()) else {
        return Ok(None);
    };
    let session = session_name(cfg, &session_slug(name, 36));
    let dir = resolve_working_dir(request.dir.clone().unwrap_or_else(|| root.to_path_buf()))?;
    let parent = request_parent(request, name);
    let policy = crate::policy::ToolPolicy::all();
    let ctx = crate::harness::HarnessCtx {
        worker: name,
        parent: &parent,
        root,
        dir: &dir,
        socket,
        policy: &policy,
        session: &session,
        resume: request.resume,
        fresh: request.fresh,
    };
    spawn_hook_args(plugin, &ctx).map(Some)
}

/// `hooks.status`: the status a plugin reports for one worker.
///
/// The exit code is the status: 0 running, 1 waiting, 2 done, 3 error. Any
/// other code is a load error, so the caller warns and keeps the source it
/// already had.
fn status_hook_status(
    p: &Plugin,
    ctx: &crate::harness::HarnessCtx,
) -> Result<&'static str, String> {
    let argv = p.hooks.status.as_ref().expect("caller checked for the hook");
    let shown = display_safe(&p.name, false);
    let (code, _line) = run_hook_line(argv, &hook_request("status", ctx), ctx.root)
        .map_err(|e| format!("status hook `{}`: {}", shown, e))?;
    match code {
        Some(0) => Ok("running"),
        Some(1) => Ok("waiting"),
        Some(2) => Ok("done"),
        Some(3) => Ok("error"),
        other => Err(format!(
            "status hook `{}` returned {}",
            shown,
            other
                .map(|c| c.to_string())
                .unwrap_or_else(|| "no exit code".into())
        )),
    }
}

/// Warn about a status hook that cannot answer, once per plugin.
///
/// A status pass runs every tick, so a plugin that keeps answering with an
/// unknown code would otherwise write the same line to the log every tick.
/// The table is keyed by plugin alone: one broken plugin must not silence
/// another, and a plugin that alternates messages cannot grow the table past
/// `MAX_TRACKED`.
fn warn_status_hook_once(plugin: &str, message: &str) {
    // How many plugins are remembered.
    const MAX_TRACKED: usize = 16;
    static LAST: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    let last = LAST.get_or_init(|| Mutex::new(Vec::new()));
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    if last.iter().any(|seen| seen.as_str() == plugin) {
        return;
    }
    // A plugin the table has never seen evicts the oldest entry.
    if last.len() >= MAX_TRACKED {
        last.remove(0);
    }
    last.push(plugin.to_string());
    crate::log::warning("plugin", message);
}

/// The two name collisions a spawn refuses, over one registry snapshot.
///
/// The spawn body runs this twice: on the snapshot the caller listed, and
/// again under the lock once the mcp hook has run outside it, so the
/// check-then-create sequence stays one transaction.
fn check_spawn_collisions(existing: &[Worker], name: &str, session: &str) -> Result<(), String> {
    if existing.iter().any(|a| &*a.name == name) {
        return Err(format!("worker `{}` already exists", name));
    }
    if let Some(occupant) = existing.iter().find(|a| &*a.session == session) {
        return Err(format!(
            "session `{}` is already used by `{}`; choose a more distinctive name",
            display_safe(session, false),
            display_safe(&occupant.name, false)
        ));
    }
    Ok(())
}

pub fn spawn(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    mut request: SpawnRequest,
) -> Result<Spawned, String> {
    // A spawn hook is an external process with side effects of its own, so a
    // spawn that validation will refuse must not trigger it. When a hook is
    // declared, the cheap validation runs first against a lock-free snapshot:
    // an invalid name, harness or collision is rejected before the plugin
    // sees the request. The authoritative check-then-create sequence under the
    // flock below is unchanged; this pre-check only decides whether to call
    // the hook at all.
    if !request.pending && request.hook_args.is_none() && spawn_hook_declared(cfg, &request) {
        let name = request.name.trim();
        check_name(name)?;
        resolve_harness(cfg, &request.harness, &request.model)?;
        let session = session_name(cfg, &session_slug(name, 36));
        check_spawn_collisions(&crate::registry::list(root)?, name, &session)?;
        if tmux.has_session(&session) {
            return Err(format!(
                "tmux session `{}` already exists but is not tracked; close it or choose another name",
                display_safe(&session, false)
            ));
        }
    }
    // The spawn hook is an external process: it runs before the flock, so a
    // slow plugin can never queue the registry behind it. A caller that ran it
    // earlier (restart before the kill) hands the answer over so it is not
    // run twice. A pending worker is only a record: the hook belongs to the
    // real launch, so `approve` runs it once instead of here and again there.
    let hook_args = if request.pending {
        None
    } else {
        match request.hook_args.take() {
            Some(args) => Some(args),
            None => spawn_hook_args_for(cfg, root, tmux.socket(), &request)?,
        }
    };
    // Serialise the check-then-create sequence: two concurrent spawns of the
    // same name would otherwise both pass the duplicate check.
    let lock = crate::registry::lock(root)?;
    // One listing answers the duplicate-name check, the session-occupant
    // check, orchestrator inference and the depth: a spawn used to list the
    // registry three times, which was 170 ms of a 360 ms spawn at 1000
    // workers.
    let existing = crate::registry::list(root)?;
    spawn_with_existing(root, cfg, tmux, request, &existing, lock, hook_args)
}

/// The body of `spawn`, over a registry snapshot the caller already holds.
///
/// The caller passes the lock it took before the listing; the body drops it at
/// the same three points `spawn` always did, so neither the mcp hook nor the
/// launch ever runs under the flock. `spawn_team` lists again under each
/// member's lock before calling this, so the snapshot is fresh at the moment
/// the collision check runs.
fn spawn_with_existing(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    request: SpawnRequest,
    existing: &[Worker],
    lock: crate::registry::RegistryLock,
    hook_args: Option<Vec<String>>,
) -> Result<Spawned, String> {
    let name = request.name.trim();
    check_name(name)?;
    let slug = session_slug(name, 36);
    let session = session_name(cfg, &slug);
    if !session
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(format!(
            "invalid session name `{}`: use only letters, digits, - and _",
            session
        ));
    }
    check_spawn_collisions(existing, name, &session)?;
    if tmux.has_session(&session) {
        return Err(format!(
            "tmux session `{}` already exists but is not tracked; close it or choose another name",
            display_safe(&session, false)
        ));
    }

    let dir = resolve_working_dir(request.dir.clone().unwrap_or_else(|| root.to_path_buf()))?;
    let harness = resolve_harness(cfg, &request.harness, &request.model)?;
    let task = request.task.trim().to_string();
    // Configured aliases such as `prime-fast` resolve through the same
    // classifier as the built-in name; an exact match skipped identity
    // tracking and resume for every alias.
    let kind = crate::harness::HarnessKind::from_name(&harness.name);
    let is_prime = is_prime_harness(&harness.name);
    let (prime_session_file, prime_session_id, prime_resume) = prime_state(&request, is_prime);
    let (orchestrator, parent, depth) = resolve_lineage(cfg, tmux, &request, name, existing)?;
    let mx_tools = resolve_tools(root, request.mx_tools.as_deref(), &parent)?;
    let (objective_slug, objective_doc) = resolve_objective(root, &request.objective);
    let brief_text = build_brief(
        cfg,
        name,
        &task,
        &dir,
        &session,
        &orchestrator,
        &parent,
        root,
        &objective_slug,
        &objective_doc,
        &mx_tools,
    );

    // `--approve`: the request is validated and recorded, then stops here. No
    // MCP wiring is written and no session is created, so a denied worker
    // leaves nothing behind but the record the audit needs.
    if request.pending {
        let mut agent = build_record(
            &request,
            name,
            &harness.name,
            &task,
            &dir,
            &session,
            &orchestrator,
            &parent,
            depth,
            tmux.socket(),
            prime_session_file,
            prime_session_id,
            &mx_tools,
            &objective_slug,
            crate::util::now_secs(),
        );
        // The deadline is resolved here, not in the sweep: the per-spawn
        // `--approve-timeout` must survive a restart of the dashboard, and the
        // sweep only ever reads it back.
        let timeout = if request.approve_timeout_secs == 0 {
            cfg.general.approve_timeout_secs
        } else {
            request.approve_timeout_secs
        };
        set_approval_deadline(
            root,
            name,
            (timeout > 0).then(|| crate::util::now_secs() + timeout),
        );
        agent.status = "pending".into();
        crate::registry::save(root, &agent)?;
        drop(lock);
        return Ok(Spawned {
            agent,
            warnings: Vec::new(),
        });
    }

    // `hooks.mcp` is an external process: it must not run under the flock, or
    // a slow plugin queues every registry writer behind it. The lock goes for
    // the wiring and comes back for the record, and the collisions are
    // re-checked under it so the check-then-create sequence stays one
    // transaction.
    drop(lock);
    let mcp = crate::mcpconfig::setup_for(
        root,
        cfg,
        &harness.name,
        name,
        &parent,
        &dir,
        tmux.socket(),
        &mx_tools,
    )?;
    let lock = crate::registry::lock(root)?;
    let existing = crate::registry::list(root)?;
    check_spawn_collisions(&existing, name, &session)?;
    let mut plan = kind.driver().spawn_plan(&crate::harness::HarnessCtx {
        worker: name,
        parent: &parent,
        root,
        dir: &dir,
        socket: tmux.socket(),
        policy: &mx_tools,
        session: &session,
        resume: request.resume,
        fresh: request.fresh,
    })?;
    // A plugin named after the harness adds arguments to the launch argv: the
    // driver's own flags (`--session-dir`, `--socket`) must survive, or a
    // resumed worker would not find its session.
    if let Some(args) = hook_args {
        plan.args.extend(args);
    }
    let command_args = [mcp.args.clone(), plan.args].concat();
    let prime_file_text = prime_session_file
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let prime_id_text = prime_session_id.clone().unwrap_or_default();
    let vars = Vars {
        name,
        task: &task,
        dir: dir.to_str().unwrap_or(""),
        session: &session,
        orchestrator: &orchestrator,
        parent: &parent,
        root: root.to_str().unwrap_or(""),
        brief: &brief_text,
        model: &request.model,
        // Session options belong before the prompt: OMP stops parsing its
        // flags after the positional message.
        mcp_args: &command_args,
        prime_session_file: &prime_file_text,
        prime_session_id: &prime_id_text,
        home: &crate::util::home_dir()
            .map(|h| h.display().to_string())
            .unwrap_or_default(),
        uid: &crate::util::uid().to_string(),
        runtime: &crate::util::runtime_dir(),
        objective: &objective_slug,
        objective_text: &objective_doc,
    };
    // `resume_args` is the configured resume mode, except for Prime: it resumes
    // only once a session file was discovered, and a missing one must fall back
    // to a fresh launch instead of `--resume ''`.
    let resume_command = request.resume
        && !request.fresh
        && if kind.status_source() == crate::harness::StatusSource::PrimeRoster {
            prime_resume
        } else {
            !harness.resume_args.is_empty()
        };
    let command = if resume_command {
        harness.build_resume_command(&vars)
    } else {
        harness.build_command(&vars)
    };

    let envs = build_envs(
        name,
        &session,
        &orchestrator,
        root,
        &parent,
        depth,
        &brief_text,
        tmux.socket(),
        &mx_tools,
    );
    let now = crate::util::now_secs();
    let agent = build_record(
        &request,
        name,
        &harness.name,
        &task,
        &dir,
        &session,
        &orchestrator,
        &parent,
        depth,
        tmux.socket(),
        prime_session_file,
        prime_session_id,
        &mx_tools,
        &objective_slug,
        now,
    );
    // Write the record while the lock is still held: the name is reserved
    // before the lock goes, so a concurrent spawn of the same name still fails
    // its duplicate check.
    if let Err(e) = crate::registry::save(root, &agent) {
        return Err(format!(
            "cannot save agent state: {}",
            display_safe(&e, false)
        ));
    }
    // The flock must not cover the launch: `tmux new-session` starts the
    // harness process and can block for seconds, which used to queue every
    // other registry writer behind the slowest spawn.
    drop(lock);
    start_session(root, cfg, tmux, harness, &session, &dir, &command, &envs, &agent)?;
    let mut warnings = post_session_warnings(
        cfg,
        tmux,
        &session,
        &orchestrator,
        kind,
        &task,
        request.resume,
        request.fresh,
        &brief_text,
        &harness.name,
    );
    if let Some(spawned) = record_prime_identity(root, harness, &agent, is_prime, &mut warnings)? {
        return Ok(spawned);
    }
    Ok(Spawned { agent, warnings })
}

/// `mx worker approve NAME`: launch a worker that was spawned with `--approve`.
///
/// The pending record is removed before the launch — `spawn` refuses a
/// duplicate name — and put back if the launch fails, so one transient error
/// does not cost the operator the request.
pub fn approve(root: &Path, cfg: &Config, tmux: &Tmux, name: &str) -> Result<Spawned, String> {
    // Hold the lock across the status check and the removal: a concurrent
    // `deny`, or a second `approve`, must not slip in between and launch a
    // record that is no longer pending.
    let lock = crate::registry::lock(root)?;
    let pending = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", display_safe(name, false)))?;
    if &*pending.status != "pending" {
        return Err(format!(
            "worker `{}` is `{}`; only a pending worker can be approved",
            display_safe(name, false),
            display_safe(pending.status_label(), false)
        ));
    }
    let request = SpawnRequest {
        name: pending.name.to_string(),
        harness: pending.harness.to_string(),
        task: pending.task.to_string(),
        dir: Some(pending.dir.to_path_buf()),
        resume: false,
        fresh: false,
        created: Some(pending.created),
        orchestrator: Some(pending.orchestrator.to_string()),
        // `Some("")` is an explicit root: the environment the approver runs
        // in must not reparent the worker to whoever typed the command.
        parent: Some(pending.parent.to_string()),
        prime_session_file: pending.prime_session_file.as_ref().map(|p| p.to_path_buf()),
        prime_session_id: pending.prime_session_id.as_ref().map(|s| s.to_string()),
        mx_tools: pending.mx_tools.as_ref().map(|names| names.join(",")),
        objective: pending.objective.to_string(),
        model: pending.model.to_string(),
        memory_mb: None,
        pending: false,
        approve_timeout_secs: 0,
        hook_args: None,
    };
    crate::registry::remove(root, name)?;
    set_approval_deadline(root, name, None);
    // The launch is slow and takes the lock itself; it must not run under ours.
    drop(lock);
    match spawn(root, cfg, tmux, request) {
        Ok(spawned) => Ok(spawned),
        Err(e) => {
            let _ = crate::registry::save(root, &pending);
            Err(e)
        }
    }
}

/// `mx worker deny NAME [REASON]`: refuse a pending worker. The record stays,
/// marked `denied`, because the interesting question after the fact is who
/// asked for what and why it was refused — not only what ran.
pub fn deny(root: &Path, name: &str, reason: &str) -> Result<Worker, String> {
    // Same lock as `approve`: the pending check and the write are one step, or
    // an approve landing between them would launch a worker this call denies.
    let lock = crate::registry::lock(root)?;
    let mut worker = crate::registry::find(root, name)?
        .ok_or_else(|| format!("worker `{}` does not exist", display_safe(name, false)))?;
    if &*worker.status != "pending" {
        return Err(format!(
            "worker `{}` is `{}`; only a pending worker can be denied",
            display_safe(name, false),
            display_safe(worker.status_label(), false)
        ));
    }
    worker.status = "denied".into();
    worker.updated = crate::util::now_secs();
    if !reason.trim().is_empty() {
        let note = format!("denied: {}", reason.trim());
        crate::log::warning("approve", &note);
    }
    crate::registry::save(root, &worker)?;
    set_approval_deadline(root, name, None);
    drop(lock);
    Ok(worker)
}

/// Where a pending request's deadline lives: a sidecar, not a record field.
///
/// The deadline only means anything while the request is pending, and keeping
/// it out of the record keeps the on-disk shape (and every `Worker` literal)
/// untouched. The file is one decimal u64, removed by approve and deny.
fn approval_file(root: &Path, name: &str) -> PathBuf {
    project_state_dir(root).join("approvals").join(name)
}

fn set_approval_deadline(root: &Path, name: &str, deadline: Option<u64>) {
    let path = approval_file(root, name);
    match deadline {
        Some(deadline) => {
            if let Some(dir) = path.parent() {
                let _ = crate::util::ensure_dir(dir);
            }
            let _ = crate::util::atomic_write(&path, &deadline.to_string());
        }
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn approval_deadline(root: &Path, name: &str) -> Option<u64> {
    std::fs::read_to_string(approval_file(root, name))
        .ok()
        .and_then(|text| text.trim().parse().ok())
}

/// Deny pending workers whose approval deadline has passed. Called from the
/// status refresh, so a request nobody answers stops being pending instead of
/// waiting forever.
///
/// The deadline is the one resolved at spawn time and kept beside the record
/// (`.mx/approvals/NAME`); the config value is the fallback for a request that
/// has no sidecar. Returns the names it denied, so a caller can say so.
pub fn sweep_approvals(root: &Path, cfg: &Config, workers: &mut [Worker]) -> Vec<String> {
    let fallback = cfg.general.approve_timeout_secs;
    let now = crate::util::now_secs();
    let mut denied = Vec::new();
    for worker in workers.iter_mut() {
        if &*worker.status != "pending" {
            continue;
        }
        let deadline = match approval_deadline(root, &worker.name) {
            Some(deadline) => deadline,
            None if fallback == 0 => continue,
            None => worker.updated.saturating_add(fallback),
        };
        if now < deadline {
            continue;
        }
        // Deny through a locked re-read: the snapshot was loaded before this
        // lock, so a concurrent approve/kill must not be clobbered. `update`
        // re-finds under the lock, matches identity, and only writes when the
        // live record is still pending.
        match crate::registry::update(root, worker, |live| {
            if &*live.status != "pending" {
                return false;
            }
            live.status = "denied".into();
            true
        }) {
            Ok(Some(fresh)) => {
                crate::log::warning(
                    "approve",
                    &format!(
                        "worker `{}` was not approved in time and is denied",
                        display_safe(&worker.name, false)
                    ),
                );
                set_approval_deadline(root, &worker.name, None);
                denied.push(worker.name.to_string());
                // Keep the caller's snapshot truthful about what was persisted.
                *worker = fresh;
            }
            // Gone, replaced, or no longer pending: nothing to deny.
            Ok(None) => {}
            Err(e) => crate::log::warning("approve sweep save", &e),
        }
    }
    denied
}

/// The three lists a team report is built from, filled by whichever launch
/// path ran. Bundled so the launcher takes one output parameter instead of
/// three.
#[derive(Default)]
struct TeamLaunch {
    created: Vec<Spawned>,
    failed: Vec<(String, String)>,
    deferred: Vec<String>,
}

/// One team spawn: the workers created, the ones that failed, and — when a
/// streaming budget stopped the batch early — the ones that never started.
pub struct TeamSpawned {
    pub created: Vec<Spawned>,
    pub failed: Vec<(String, String)>,
    /// Members the stream did not reach before its settle timeout. They were
    /// never started, so they are not failures; a caller that wants them
    /// replays the spec or raises the timeout.
    pub deferred: Vec<String>,
}

impl TeamSpawned {
    /// The report both surfaces return: the MCP tool and `mx worker
    /// spawn-team` must answer the same thing, or a caller cannot switch
    /// between them without re-reading its own parsing code.
    pub fn to_json(&self) -> String {
        let created: Vec<String> = self
            .created
            .iter()
            .map(|spawned| {
                format!(
                    "{{\"name\":{},\"session\":{},\"harness\":{}}}",
                    crate::registry::json_string(&spawned.agent.name),
                    crate::registry::json_string(&spawned.agent.session),
                    crate::registry::json_string(&spawned.agent.harness)
                )
            })
            .collect();
        let failed: Vec<String> = self
            .failed
            .iter()
            .map(|(name, error)| {
                format!(
                    "{{\"name\":{},\"error\":{}}}",
                    crate::registry::json_string(name),
                    crate::registry::json_string(error)
                )
            })
            .collect();
        // Warnings were invisible before: a team reported as created even
        // when every member failed to get its return key bound.
        let warnings: Vec<String> = self
            .created
            .iter()
            .flat_map(|spawned| {
                spawned.warnings.iter().map(|warning| {
                    format!(
                        "{{\"name\":{},\"warning\":{}}}",
                        crate::registry::json_string(&spawned.agent.name),
                        crate::registry::json_string(warning)
                    )
                })
            })
            .collect();
        // `deferred` is appended only when it is non-empty: a team that
        // started everyone keeps the exact report shape callers already parse.
        let deferred = if self.deferred.is_empty() {
            String::new()
        } else {
            format!(
                ",\"deferred\":[{}]",
                self.deferred
                    .iter()
                    .map(|name| crate::registry::json_string(name))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        format!(
            "{{\"created\":[{}],\"failed\":[{}],\"warnings\":[{}]{}}}",
            created.join(","),
            failed.join(","),
            warnings.join(","),
            deferred
        )
    }
}

/// The streaming budget for one team: how many members may run at once, and
/// how much memory they may declare between them. Both are optional, and a
/// team with neither starts every member at once, exactly as it did before
/// there was a budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamBudget {
    /// `--max-in-flight`: at most this many members running at once.
    pub max_in_flight: Option<usize>,
    /// `--memory-budget`: the declared memory the running members may add up
    /// to, in MB.
    pub memory_mb: Option<u64>,
    /// How long the stream waits for a running member to settle before it
    /// stops and reports the members it never started. Zero means "use the
    /// surface default".
    pub settle_secs: u64,
}

impl StreamBudget {
    /// Read the optional budget fields out of a spec object. Absent, null and
    /// zero all mean "no budget": a zero limit would deadlock the stream, and
    /// a caller that writes one means "unset".
    fn from_json(object: &[(String, crate::registry::Json)]) -> Result<Self, String> {
        let field = |key: &str| object.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        let number = |key: &str| -> Result<Option<u64>, String> {
            match field(key) {
                None | Some(crate::registry::Json::Null) => Ok(None),
                Some(value) => Ok(value.as_u64().filter(|n| *n > 0)),
            }
        };
        Ok(StreamBudget {
            max_in_flight: number("max_in_flight")?.map(|n| n as usize),
            memory_mb: number("memory_budget_mb")?,
            settle_secs: number("stream_timeout_secs")?.unwrap_or(0),
        })
    }
}

/// What the stream is allowed to do, decided once from the budget and the
/// members' own declarations. Pure arithmetic: the whole batching policy is
/// here, so it is testable without a tmux server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamPlan {
    /// How many members may be in flight at once.
    pub cap: usize,
    /// Assumed cost of each member, in MB, in spec order. Zero means "the
    /// budget does not constrain this member".
    pub estimates: Vec<u64>,
    /// The ceiling the estimates add up to, when there is one.
    pub budget: Option<u64>,
}

impl StreamPlan {
    pub fn is_streaming(&self) -> bool {
        self.cap != usize::MAX || self.budget.is_some()
    }
}

/// Build the streaming plan for `declared` (one entry per member, in spec
/// order) under `budget`.
///
/// The per-member estimate is the member's own declaration, or an even share
/// of the budget across the members that could run at once. Without
/// `--max-in-flight` the budget alone decides the cap: the biggest declared
/// member is assumed to be the one that sets the room, and a team where nobody
/// declares anything is assumed to cost the whole budget per member, so it
/// runs one at a time. That is the safe reading of a budget with no other
/// information, and it is what makes `--memory-budget` alone useful.
pub fn plan_stream(declared: &[Option<u64>], budget: StreamBudget) -> StreamPlan {
    let cap = match budget.max_in_flight {
        Some(cap) => cap.max(1),
        None if budget.memory_mb.is_some() => {
            let biggest = declared.iter().flatten().copied().max();
            match (budget.memory_mb, biggest) {
                (Some(total), Some(biggest)) => (total / biggest.max(1)).max(1) as usize,
                _ => 1,
            }
        }
        None => usize::MAX,
    };
    let share = budget.memory_mb.map(|total| total / (cap.max(1) as u64));
    let estimates = declared
        .iter()
        .map(|declared| declared.unwrap_or(share.unwrap_or(0)))
        .collect();
    StreamPlan {
        cap,
        estimates,
        budget: budget.memory_mb,
    }
}

/// Which members may start now, in spec order, given the members already in
/// flight and the first index not started yet.
///
/// A member starts while there is room in the cap and room in the budget. A
/// member whose own estimate is bigger than the whole budget still starts,
/// alone: an estimate is a scheduling hint, not a refusal, and refusing it
/// would make the team unstartable. Nothing else starts with it.
pub fn ready_to_start(plan: &StreamPlan, running: &[usize], next: usize) -> Vec<usize> {
    let mut chosen: Vec<usize> = Vec::new();
    let mut used: u64 = running.iter().map(|index| plan.estimates[*index]).sum();
    for index in next..plan.estimates.len() {
        if running.len() + chosen.len() >= plan.cap {
            break;
        }
        let cost = plan.estimates[index];
        let over = plan
            .budget
            .is_some_and(|budget| used.saturating_add(cost) > budget);
        // Over the budget: wait for the room, unless this member would run
        // alone anyway (nothing in flight and nothing chosen yet).
        if over && (!chosen.is_empty() || !running.is_empty()) {
            break;
        }
        chosen.push(index);
        used = used.saturating_add(cost);
        if over {
            break;
        }
    }
    chosen
}

/// Poll the registry until one of `names` reaches a finished status (or its
/// pane is gone), or `timeout` elapses. Returns the names that settled and
/// whether the timeout was hit.
///
/// The stream needs "did anything free up", not the full `wait` report: it
/// must not block on the whole team, and it must not call a quiet pane
/// finished. A finished status or a dead pane is the only thing that frees
/// memory, so it is the only thing that settles a member here.
fn settle_any(
    root: &Path,
    cfg: &Config,
    names: &[String],
    timeout: Duration,
) -> (Vec<String>, bool) {
    let deadline = std::time::Instant::now() + timeout;
    let mut settled = Vec::new();
    let mut live: Vec<String> = names.to_vec();
    // The previous pass's listing, recycled so an unchanged record is moved
    // across instead of re-read and re-parsed on every poll.
    let mut prev: Option<crate::registry::Listing> = None;
    loop {
        let (pass, mut workers) = match crate::registry::list_snapshot(root, prev.take()) {
            Ok(crate::registry::Listing { pass, workers }) => (pass, workers),
            // A registry that cannot be read is not an empty one: retrying is
            // the only honest answer, and the deadline still bounds it.
            Err(_) => {
                if std::time::Instant::now() >= deadline {
                    return (settled, true);
                }
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
        };
        let _ = refresh_statuses(root, Some(cfg), &mut workers, true);
        live.retain(|name| {
            let Some(worker) = workers.iter().find(|w| &*w.name == name.as_str()) else {
                return false;
            };
            if is_finished_status(&worker.status) {
                settled.push(name.clone());
                return false;
            }
            true
        });
        if live.is_empty() {
            return (settled, false);
        }
        if std::time::Instant::now() >= deadline {
            return (settled, true);
        }
        prev = Some(crate::registry::Listing { pass, workers });
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// One member of a team specification, before it becomes a `SpawnRequest`.
pub struct TeamMember {
    pub name: String,
    pub task: String,
    pub harness: Option<String>,
    pub mx_tools: Option<String>,
    pub model: Option<String>,
    /// Declared memory footprint in MB, used by the streaming budget. A
    /// member that declares none is assumed to cost an even share of the
    /// budget.
    pub memory_mb: Option<u64>,
}

/// A parsed `spawn_team` specification: the fields shared by every member,
/// plus one entry per worker. Parsing lives here rather than in each caller
/// so the MCP tool and the CLI accept exactly the same shape.
pub struct TeamSpec {
    pub objective: String,
    pub directory: Option<PathBuf>,
    pub mx_tools: Option<String>,
    /// Harness for every member that names none. A team usually runs one
    /// harness, and repeating it in twelve members is how a spec drifts.
    pub harness: Option<String>,
    /// Streaming budget for the whole team. The default starts every member
    /// at once, which is what a team did before there was a budget.
    pub budget: StreamBudget,
    pub members: Vec<TeamMember>,
}

impl TeamSpec {
    /// Turn the specification into spawn requests for one parent.
    pub fn requests(self, parent: Option<String>, default_harness: &str) -> Vec<SpawnRequest> {
        self.members
            .into_iter()
            .map(|member| SpawnRequest {
                name: member.name,
                harness: member
                    .harness
                    .or_else(|| self.harness.clone())
                    .unwrap_or_else(|| default_harness.to_string()),
                task: member.task,
                dir: self.directory.clone(),
                parent: parent.clone(),
                // A member may narrow the team policy; a member that names
                // none inherits the team's.
                mx_tools: member.mx_tools.or_else(|| self.mx_tools.clone()),
                objective: self.objective.clone(),
                model: member.model.unwrap_or_default(),
                memory_mb: member.memory_mb,
                ..SpawnRequest::default()
            })
            .collect()
    }
}

/// Read a team specification from the JSON shape both surfaces accept:
/// `{"objective":…,"directory":…,"mx_tools":…,"workers":[…]}`
/// where each worker is `{"name":…,"task":…,"harness":…,"mx_tools":…}`.
pub fn team_spec_from_json(
    spec: &crate::registry::Json,
    default_harness: &str,
) -> Result<TeamSpec, String> {
    let object = spec
        .as_object()
        .ok_or("the team spec must be a JSON object")?;
    let field = |key: &str| object.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    let text = |key: &str| match field(key) {
        None | Some(crate::registry::Json::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| format!("`{}` must be a string", key)),
    };
    let members_json = match field("workers") {
        Some(crate::registry::Json::Array(items)) => items,
        _ => return Err("the team spec needs a `workers` array".to_string()),
    };
    if members_json.is_empty() {
        return Err("the team spec needs at least one worker".to_string());
    }
    let mut members = Vec::new();
    for (i, item) in members_json.iter().enumerate() {
        let member = item
            .as_object()
            .ok_or_else(|| format!("`workers[{}]` must be an object", i))?;
        let pick = |key: &str| member.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        let name = pick("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("`workers[{}].name` is required", i))?;
        let task = pick("task")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("`workers[{}].task` is required", i))?;
        let optional = |key: &str| match pick(key) {
            None | Some(crate::registry::Json::Null) => Ok(None),
            Some(value) => value
                .as_str()
                .map(|s| Some(s.to_string()))
                .ok_or_else(|| format!("`workers[{}].{}` must be a string", i, key)),
        };
        let memory_mb =
            match pick("memory_mb") {
                None | Some(crate::registry::Json::Null) => None,
                Some(value) => Some(value.as_u64().filter(|mb| *mb > 0).ok_or_else(|| {
                    format!("`workers[{}].memory_mb` must be a positive integer", i)
                })?),
            };
        members.push(TeamMember {
            name: name.to_string(),
            task: task.to_string(),
            harness: optional("harness")?,
            mx_tools: optional("mx_tools")?,
            model: optional("model")?,
            memory_mb,
        });
    }
    // Referenced so an unused default harness is still a compile-time part of
    // the contract: `TeamSpec::requests` fills the gap, and every member that
    // named none must end up with one.
    let _ = default_harness;
    Ok(TeamSpec {
        objective: text("objective")?.unwrap_or_default(),
        directory: text("directory")?.map(PathBuf::from),
        mx_tools: text("mx_tools")?,
        harness: text("harness")?,
        budget: StreamBudget::from_json(object)?,
        members,
    })
}

/// Spawn several workers for one objective in a single call.
///
/// Everything that can be checked without touching tmux is checked first, for
/// every member, before the first session exists: a tmux session cannot be
/// rolled back, so a batch that fails halfway leaves live workers behind. The
/// return value says exactly which of them were created, and the caller
/// decides whether a partial team is useful.
///
/// The budget is optional, and with none this is the batch it always was:
/// every member starts at once. With one, the members start in spec order, at
/// most `cap` at a time and only while their declared memory adds up to the
/// budget; as a member settles the next one takes its place. The call still
/// returns once, with one report: it is synchronous from the caller's view,
/// and the price of that is the settle timeout — a member that has not settled
/// by then leaves the rest of the team in `deferred` instead of blocking
/// forever.
///
/// With no budget this is exactly `spawn_team`: every member starts at once.
/// With `--max-in-flight` and/or `--memory-budget` the members start in spec
/// order, at most `cap` at a time and only while their declared memory adds up
/// to the budget; as a member settles the next one takes its place. The call
/// still returns once, with one report: it is synchronous from the caller's
/// view, and the price of that is the settle timeout — a member that has not
/// settled by then leaves the rest of the team in `deferred` instead of
/// blocking forever.
pub fn spawn_team(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    requests: Vec<SpawnRequest>,
    budget: StreamBudget,
) -> Result<TeamSpawned, String> {
    if requests.is_empty() {
        return Err("a team needs at least one worker".to_string());
    }
    if requests.len() > MAX_TEAM {
        return Err(format!(
            "a team is at most {} workers; split it or spawn the rest with spawn_worker",
            MAX_TEAM
        ));
    }
    for (i, request) in requests.iter().enumerate() {
        let name = request.name.trim().to_string();
        check_name(&name).map_err(|e| {
            format!(
                "worker {} (`{}`) is invalid: {}",
                i + 1,
                display_safe(&name, false),
                display_safe(&e, false)
            )
        })?;
        if requests[..i].iter().any(|r| r.name.trim() == name) {
            return Err(format!(
                "worker {} repeats the name `{}`; names must be unique inside a team",
                i + 1,
                display_safe(&name, false)
            ));
        }
        if requests[i].task.trim().is_empty() {
            return Err(format!(
                "worker {} (`{}`) has no task; a team member with nothing to do \
                 cannot report anything back",
                i + 1,
                display_safe(&name, false)
            ));
        }
        if cfg.harness(&request.harness).is_none() {
            return Err(format!(
                "worker {} (`{}`) names unknown harness `{}` (available: {})",
                i + 1,
                display_safe(&name, false),
                display_safe(&request.harness, false),
                cfg.harnesses
                    .iter()
                    .map(|h| display_safe(&h.name, false))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        // Prime spawns drop the registry lock while they poll the daemon, so
        // they cannot be part of a batch that promises one coordinated
        // creation. One at a time is slower but honest.
        if is_prime_harness(&request.harness) {
            return Err(format!(
                "worker {} (`{}`) uses the Prime harness, which cannot be part of a \
                 team: spawn it on its own with spawn_worker",
                i + 1,
                name
            ));
        }
    }
    let dir = resolve_working_dir(
        requests[0]
            .dir
            .clone()
            .unwrap_or_else(|| root.to_path_buf()),
    )?;
    if requests
        .iter()
        .any(|r| r.dir.as_ref().is_some_and(|d| d != &dir))
    {
        return Err("every member of a team must run in the same directory".to_string());
    }
    // One lock for the whole batch. `registry::lock` is reentrant on this
    // thread, so the nested `spawn` calls below take the same file lock
    // instead of deadlocking on it.
    let lock = crate::registry::lock(root)?;
    let existing = crate::registry::list(root)?;
    let sessions: Vec<String> = requests
        .iter()
        .map(|r| session_name(cfg, &session_slug(r.name.trim(), 36)))
        .collect();
    for (i, session) in sessions.iter().enumerate() {
        if let Some(occupant) = existing
            .iter()
            .find(|a| a.session.as_ref() == session.as_str())
        {
            return Err(format!(
                "worker {} (`{}`) maps to session `{}`, already used by `{}`",
                i + 1,
                display_safe(requests[i].name.trim(), false),
                display_safe(session, false),
                display_safe(&occupant.name, false)
            ));
        }
        if sessions[..i].contains(session) {
            return Err(format!(
                "workers {} and {} both map to session `{}`; choose more distinctive names",
                sessions[..i]
                    .iter()
                    .position(|s| s == session)
                    .map(|p| p + 1)
                    .unwrap_or(0),
                i + 1,
                session
            ));
        }
    }
    for (i, request) in requests.iter().enumerate() {
        let name = request.name.trim();
        if existing.iter().any(|a| &*a.name == name) {
            return Err(format!("worker `{}` already exists", name));
        }
        let tmux_session = &sessions[i];
        if tmux.has_session(tmux_session) {
            return Err(format!(
                "tmux session `{}` already exists but is not tracked; close it or choose another name",
                display_safe(tmux_session, false)
            ));
        }
    }
    // The policy is inherited once: every member has the same parent, so the
    // same ceiling applies, and a member may only narrow it.
    let parent = requests[0].parent.clone().unwrap_or_default();
    let inherited = inherited_tools(root, &parent)?;
    let depth = if parent.is_empty() {
        0
    } else {
        depth_in(&existing, &parent) + 1
    };
    if depth > cfg.general.max_depth {
        return Err(format!(
            "worker nesting limit reached (max_depth = {}); ask the orchestrator to spawn this team",
            cfg.general.max_depth
        ));
    }
    for request in &requests {
        if let Some(spec) = request.mx_tools.as_deref() {
            let requested = crate::policy::ToolPolicy::parse(spec).map_err(|e| {
                format!(
                    "worker `{}`: {}",
                    display_safe(request.name.trim(), false),
                    display_safe(&e, false)
                )
            })?;
            if !requested.is_subset_of(&inherited) {
                return Err(format!(
                    "worker `{}`: tool policy `{}` widens what its parent allows (allowed: {})",
                    display_safe(request.name.trim(), false),
                    display_safe(spec.trim(), false),
                    display_safe(&inherited.describe(), false)
                ));
            }
        }
    }
    drop(lock);
    let mut launch = TeamLaunch::default();
    // The plan is arithmetic over the requests, so it is decided before the
    // first session exists and cannot drift mid-batch.
    let declared: Vec<Option<u64>> = requests.iter().map(|r| r.memory_mb).collect();
    let plan = plan_stream(&declared, budget);
    if plan.is_streaming() {
        launch_streaming(
            root,
            cfg,
            tmux,
            requests,
            &plan,
            settle_timeout(budget.settle_secs),
            &mut launch,
        );
    } else {
        for request in requests {
            let name = request.name.trim().to_string();
            // The hook runs before the per-member lock, exactly as in `spawn`.
            let hook_args = match spawn_hook_args_for(cfg, root, tmux.socket(), &request) {
                Ok(args) => args,
                Err(e) => {
                    launch.failed.push((name, e));
                    continue;
                }
            };
            // Re-list under each member's lock: the pre-flight listing is
            // seconds old by the time a batch reaches the last member, and a
            // concurrent spawn in that gap must not slip through the
            // collision check. The hook already ran above, outside the lock.
            let result = crate::registry::lock(root).and_then(|lock| {
                let existing = crate::registry::list(root)?;
                spawn_with_existing(root, cfg, tmux, request, &existing, lock, hook_args)
            });
            match result {
                Ok(spawned) => launch.created.push(spawned),
                // A failure after the pre-flight is a real one (the harness
                // binary vanished, tmux refused the session). The workers
                // already created stay: closing them would throw away work
                // the caller paid for, and the report names exactly what
                // happened.
                Err(e) => launch.failed.push((name, e)),
            }
        }
    }
    Ok(TeamSpawned {
        created: launch.created,
        failed: launch.failed,
        deferred: launch.deferred,
    })
}

/// How long a stream waits for members to settle before it stops and reports
/// the rest as deferred. A CLI caller gets a generous default — a batch run
/// can take an hour — while an MCP caller passes its own, bounded by the tool
/// timeout.
pub const DEFAULT_SETTLE_SECS: u64 = 3600;
/// Upper bound on one settle wait, so a typo cannot wedge a caller for a day.
pub const MAX_SETTLE_SECS: u64 = 86_400;

fn settle_timeout(secs: u64) -> Duration {
    let secs = if secs == 0 { DEFAULT_SETTLE_SECS } else { secs };
    Duration::from_secs(secs.clamp(1, MAX_SETTLE_SECS))
}

/// Start the team in streaming order: as many as the plan allows, then wait
/// for one to settle, then the next. See `spawn_team`.
fn launch_streaming(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    requests: Vec<SpawnRequest>,
    plan: &StreamPlan,
    timeout: Duration,
    out: &mut TeamLaunch,
) {
    let mut slots: Vec<Option<SpawnRequest>> = requests.into_iter().map(Some).collect();
    let deadline = std::time::Instant::now() + timeout;
    let mut next = 0usize;
    // In-flight members as (index, name): the slot is taken when a member
    // starts, so the name has to be carried alongside the index.
    let mut running: Vec<(usize, String)> = Vec::new();
    while next < slots.len() || !running.is_empty() {
        let in_flight: Vec<usize> = running.iter().map(|(index, _)| *index).collect();
        for index in ready_to_start(plan, &in_flight, next) {
            let request = slots[index].take().expect("a member starts at most once");
            let name = request.name.trim().to_string();
            match spawn(root, cfg, tmux, request) {
                Ok(spawned) => {
                    out.created.push(spawned);
                    running.push((index, name));
                }
                Err(e) => out.failed.push((name, e)),
            }
            next = index + 1;
        }
        if running.is_empty() {
            // Nothing in flight and nothing startable: the team is either
            // done or the plan is stuck. A lone member over the budget is
            // allowed through, so the stuck case needs a zero cap, which the
            // plan never produces.
            break;
        }
        let names: Vec<String> = running.iter().map(|(_, name)| name.clone()).collect();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let (settled, hit_timeout) = settle_any(root, cfg, &names, remaining);
        running.retain(|(_, name)| !settled.iter().any(|done| done == name));
        if hit_timeout && settled.is_empty() {
            break;
        }
    }
    for slot in slots.iter().skip(next).flatten() {
        out.deferred.push(slot.name.trim().to_string());
    }
}

/// Upper bound on one `spawn_team` call. A batch is a fan-out, not a fleet:
/// past this the caller wants a script, not one tool call whose failure mode
/// is a partial team.
pub const MAX_TEAM: usize = 12;

/// True when `name` sits in the subtree of `ancestor` at most `depth` parent
/// hops below it. Walks upward so a cycle can only cost `depth` steps.
fn within(all: &[Worker], ancestor: &str, name: &str, depth: u64) -> bool {
    let mut current = name.to_string();
    for _ in 0..depth {
        let Some(worker) = all.iter().find(|w| *w.name == current) else {
            return false;
        };
        if &*worker.parent == ancestor {
            return true;
        }
        if worker.parent.is_empty() {
            return false;
        }
        current = worker.parent.to_string();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The batching policy, without a tmux server: the plan decides the cap
    /// and each member's assumed cost, and `ready_to_start` is the only thing
    /// that says who may run now.
    fn plan(cap: Option<usize>, budget: Option<u64>, declared: &[Option<u64>]) -> StreamPlan {
        plan_stream(
            declared,
            StreamBudget {
                max_in_flight: cap,
                memory_mb: budget,
                settle_secs: 0,
            },
        )
    }

    #[test]
    fn no_budget_starts_everyone_at_once() {
        let plan = plan(None, None, &[None, None, None]);
        assert_eq!(plan.cap, usize::MAX);
        assert_eq!(plan.estimates, vec![0, 0, 0]);
        assert!(!plan.is_streaming());
        // One call, every member, in spec order: the pre-budget behaviour.
        assert_eq!(ready_to_start(&plan, &[], 0), vec![0, 1, 2]);
    }

    #[test]
    fn max_in_flight_lets_the_next_member_in_as_one_settles() {
        let plan = plan(Some(2), None, &[None, None, None, None]);
        assert_eq!(plan.cap, 2);
        assert_eq!(ready_to_start(&plan, &[], 0), vec![0, 1]);
        // Both slots busy: nothing starts even though members remain.
        assert!(ready_to_start(&plan, &[0, 1], 2).is_empty());
        // One settled: exactly one more starts, not the whole rest.
        assert_eq!(ready_to_start(&plan, &[0], 2), vec![2]);
        assert_eq!(ready_to_start(&plan, &[1], 2), vec![2]);
        assert_eq!(ready_to_start(&plan, &[], 2), vec![2, 3]);
    }

    #[test]
    fn memory_budget_batches_members_by_their_declared_cost() {
        // 15 runs on 15.8 GB, three at a time: the wave script's arithmetic.
        let declared: Vec<Option<u64>> = std::iter::repeat_n(Some(5_200), 15).collect();
        let plan = plan(Some(3), Some(15_800), &declared);
        assert_eq!(plan.cap, 3);
        assert_eq!(plan.estimates, vec![5_200; 15]);
        // 5200 * 3 = 15600 fits; a fourth would be 20800.
        assert_eq!(ready_to_start(&plan, &[], 0), vec![0, 1, 2]);
        assert!(ready_to_start(&plan, &[0, 1, 2], 3).is_empty());
        assert_eq!(ready_to_start(&plan, &[0, 1], 3), vec![3]);
    }

    #[test]
    fn an_undeclared_member_costs_an_even_share_of_the_budget() {
        let plan = plan(Some(4), Some(8_000), &[None, None, None, None, None]);
        assert_eq!(plan.estimates, vec![2_000; 5]);
        assert_eq!(ready_to_start(&plan, &[], 0), vec![0, 1, 2, 3]);
        assert!(ready_to_start(&plan, &[0, 1, 2, 3], 4).is_empty());
    }

    #[test]
    fn a_budget_without_a_cap_runs_one_member_at_a_time() {
        // Nobody declared a footprint, so the only safe reading of the budget
        // is one member at a time.
        let solo = plan(None, Some(9_000), &[None, None, None]);
        assert_eq!(solo.cap, 1);
        assert_eq!(ready_to_start(&solo, &[], 0), vec![0]);
        assert!(ready_to_start(&solo, &[0], 1).is_empty());
        // With declarations the budget alone still decides the cap: the
        // biggest member sets the room.
        let declared = plan(None, Some(9_000), &[Some(3_000), Some(1_000), Some(3_000)]);
        assert_eq!(declared.cap, 3);
        assert_eq!(ready_to_start(&declared, &[], 0), vec![0, 1, 2]);
    }

    #[test]
    fn a_member_bigger_than_the_budget_still_starts_alone() {
        let plan = plan(Some(3), Some(1_000), &[Some(4_000), Some(10)]);
        assert_eq!(ready_to_start(&plan, &[], 0), vec![0]);
        // It is over the budget on its own, so nothing joins it.
        assert!(ready_to_start(&plan, &[0], 1).is_empty());
        // Once it settles the small member runs.
        assert_eq!(ready_to_start(&plan, &[], 1), vec![1]);
    }

    fn worker(name: &str, parent: &str, objective: &str) -> Worker {
        Worker {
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
            depth: if parent.is_empty() { 0 } else { 1 },
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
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
    fn idle_clock_prefers_the_pane_activity_over_the_record() {
        let mut w = worker("quiet", "", "");
        w.updated = 0; // record looks ancient
        w.last_output_secs = Some(5); // but the pane wrote 5 s ago
        assert!(!is_idle(&w, 100, 1_000));
        w.last_output_secs = Some(200);
        assert!(is_idle(&w, 100, 1_000));
    }

    #[test]
    fn a_task_tail_survives_a_long_wrapped_prompt() {
        let prompt = format!("{}FINAL-MARKER-42", "x".repeat(500));
        assert_eq!(task_tail(&prompt), prompt[prompt.len() - 32..]);
        assert_eq!(task_tail("short"), "short");
        assert!(task_tail("   ").trim().is_empty());
    }

    #[test]
    fn an_objective_scope_selects_only_its_workers() {
        let all = [
            worker("alpha", "", "ship it"),
            worker("beta", "alpha", "ship it"),
            worker("gamma", "", "other goal"),
            worker("delta", "", ""),
        ];
        let scope = BroadcastScope::Objective("ship it".to_string());
        let names: Vec<&str> = all
            .iter()
            .filter(|w| in_scope(&scope, w))
            .map(|w| &*w.name)
            .collect();
        // The slug matches, not the raw text: callers pass what they wrote.
        assert_eq!(names, vec!["alpha", "beta"]);
        // An empty objective text never matches, matching the tool contract
        // that a scope must name something.
        let empty = BroadcastScope::Objective(String::new());
        assert!(all.iter().all(|w| !in_scope(&empty, w)));
    }

    #[test]
    fn a_parent_scope_selects_only_direct_children() {
        let all = [
            worker("lead", "", ""),
            worker("kid", "lead", ""),
            worker("grandkid", "kid", ""),
            worker("other", "someone-else", ""),
        ];
        let scope = BroadcastScope::Parent("lead".to_string());
        let names: Vec<&str> = all
            .iter()
            .filter(|w| in_scope(&scope, w))
            .map(|w| &*w.name)
            .collect();
        // Only depth-1 children: a deeper subtree is `message_children`'s
        // depth knob, not this scope.
        assert_eq!(names, vec!["kid"]);
    }

    #[test]
    fn the_caller_and_its_ancestors_are_excluded() {
        // grandkid -> kid -> lead: a broadcast from grandkid must not reach
        // itself, kid or lead, but still reaches its own children and
        // unrelated workers.
        let all = vec![
            worker("lead", "", ""),
            worker("kid", "lead", ""),
            worker("grandkid", "kid", ""),
            worker("grandgrandkid", "grandkid", ""),
            worker("rival", "", ""),
        ];
        let excluded = exclusion_set(&all, "grandkid");
        assert!(excluded.contains("grandkid"));
        assert!(excluded.contains("kid"));
        assert!(excluded.contains("lead"));
        assert!(!excluded.contains("grandgrandkid"));
        assert!(!excluded.contains("rival"));
        // An empty caller (the orchestrator's plain CLI) excludes nothing.
        assert!(exclusion_set(&all, "").is_empty());
        // A parent loop terminates without a duplicate.
        let mut looped = worker("a", "b", "");
        looped.name = "a".into();
        let mut looped_b = worker("b", "a", "");
        looped_b.name = "b".into();
        let excluded = exclusion_set(&[looped, looped_b], "a");
        assert_eq!(excluded.len(), 2);
    }

    #[test]
    fn a_no_match_scope_label_reads_like_waits() {
        // The exact phrase wait_workers already prints for an empty scope,
        // so one mistake has one message everywhere.
        assert_eq!(
            scope_label(&BroadcastScope::Objective("Ship It!".to_string())),
            format!("objective `{}`", crate::objective::slug("Ship It!"))
        );
        assert_eq!(
            scope_label(&BroadcastScope::Parent("lead".to_string())),
            "parent `lead`"
        );
    }

    #[test]
    fn a_missing_harness_binary_names_the_harness_and_alternatives() {
        let cfg = Config::default();
        let harness = cfg.harness("claude").expect("claude is built in");
        let available: Vec<String> = cfg.harnesses.iter().map(|h| h.name.clone()).collect();
        let shell = "harness exited immediately in `mx-agent-1`: zsh:1: command not found: claude";
        let hint = missing_harness_hint(shell, harness, &available).expect("a hint");
        assert!(hint.contains("harness `claude` is not installed"), "{hint}");
        assert!(hint.contains("available:"), "{hint}");
        assert!(hint.contains("omp"), "{hint}");
        // A different failure keeps its raw text: only the missing-binary case
        // is rewritten.
        assert!(missing_harness_hint("pane died", harness, &available).is_none());
        // A shell that names another command is not this harness.
        let other = "zsh:1: command not found: codex";
        assert!(missing_harness_hint(other, harness, &available).is_none());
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

/// The workers below `ancestor`, at most `depth` parent hops down.
///
/// depth 1 is the direct children. A larger value reaches a subtree, which is
/// what lets a team leader address its squad with one broadcast. Both the MCP
/// `message_children` tool and `mx worker children --depth` read this, so the
/// two surfaces cannot disagree about who is in the subtree.
pub fn subtree(root: &Path, ancestor: &str, depth: u64) -> Result<Vec<Worker>, String> {
    let all = crate::registry::list(root)?;
    subtree_from(&all, ancestor, depth)
}

/// [`subtree`] over a registry listing the caller already parsed, so a command
/// that needs the records itself does not make the walk re-read the store.
pub fn subtree_from(all: &[Worker], ancestor: &str, depth: u64) -> Result<Vec<Worker>, String> {
    if ancestor.trim().is_empty() || depth == 0 {
        return Ok(Vec::new());
    }
    // The direct-children case is answered exactly, without a walk: a record
    // whose parent link points back into itself must still appear once.
    if depth == 1 {
        return Ok(all
            .iter()
            .filter(|w| &*w.parent == ancestor)
            .cloned()
            .collect());
    }
    Ok(all
        .iter()
        .filter(|w| within(all, ancestor, &w.name, depth))
        .cloned()
        .collect())
}

/// What one broadcast addresses: an objective, or the children of one worker.
#[derive(Clone, Debug, Default)]
pub enum BroadcastScope {
    #[default]
    All,
    Objective(String),
    Parent(String),
}

/// The outcome of one broadcast. `delivered` and `failed` carry one entry
/// per live target; the caller reports them, the registry carries nothing.
pub struct BroadcastResult {
    pub delivered: Vec<String>,
    pub failed: Vec<String>,
}

/// The caller and every ancestor of it: one name per pane on the chain a
/// reply already travels up. A broadcast is a message down the tree; a
/// target in this set would be the conversation talking to itself. The
/// chain walk stops at the first missing record or a link it has already
/// seen, so a parent loop costs at most one lap.
pub fn exclusion_set(all: &[Worker], caller: &str) -> std::collections::HashSet<String> {
    let mut excluded: std::collections::HashSet<String> = std::collections::HashSet::new();
    if caller.trim().is_empty() {
        return excluded;
    }
    excluded.insert(caller.to_string());
    let mut current = caller.to_string();
    while let Some(w) = all.iter().find(|w| *w.name == current) {
        if w.parent.is_empty() || excluded.contains(&*w.parent) {
            break;
        }
        excluded.insert(w.parent.to_string());
        current = w.parent.to_string();
    }
    excluded
}

/// True when `w` is a target of `scope`. The objective matches on its
/// slug, like every other objective selector in mx, so a caller passing
/// the raw objective text still selects its team.
pub fn in_scope(scope: &BroadcastScope, w: &Worker) -> bool {
    match scope {
        BroadcastScope::All => true,
        BroadcastScope::Objective(objective) => {
            !objective.trim().is_empty() && *w.objective == crate::objective::slug(objective)
        }
        BroadcastScope::Parent(parent) => {
            !parent.trim().is_empty() && &*w.parent == parent.as_str()
        }
    }
}

/// The scope rendered the way `wait_workers` names one, so the two share
/// a phrase for the same mistake.
fn scope_label(scope: &BroadcastScope) -> String {
    match scope {
        BroadcastScope::Objective(o) => format!("objective `{}`", crate::objective::slug(o)),
        BroadcastScope::Parent(p) => format!("parent `{}`", display_safe(p, false)),
        BroadcastScope::All => "the selector".to_string(),
    }
}

/// One message to every live worker of a scope, concurrently.
///
/// The caller and its ancestors are never targets: an orchestrator
/// addressing its own team must not message itself, and a worker that
/// includes its own parent chain would talk to the conversation it is
/// already inside. A scope whose only matches are the caller or its
/// ancestors matches nothing, and `wait_workers`'s precedent applies: an
/// error, not a quiet success a caller could read as "all done".
///
/// The sends run on bounded worker threads — at most 8, never more than
/// the targets — because every `send_text` waits out a measured 100 ms
/// Enter gap and a wide-enough fan-out would serialise for whole seconds
/// otherwise. The registry lock is held per send, never across the fan-out.
///
/// A dead target fails its own delivery (`name: not running`) instead of
/// shortening the list: a broadcast to nobody must not look like success.
pub fn broadcast(
    root: &Path,
    caller: &str,
    scope: &BroadcastScope,
    message: &str,
) -> Result<BroadcastResult, String> {
    if message.trim().is_empty() {
        return Err("message cannot be empty".to_string());
    }
    let all = crate::registry::list(root)?;
    let excluded = exclusion_set(&all, caller);
    let scoped = !matches!(scope, BroadcastScope::All);
    let mut delivered: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    // One pass over the registry replaces the old targets -> live -> sendable
    // scans (three clones of the worker list): each record is filtered by
    // scope, then by the caller chain, then by liveness, building the send
    // queue and the dead-target failure list as it goes. `had_live` records
    // whether any in-scope target survived the caller chain, which is what the
    // scoped "no worker matches" guard needs.
    let mut sendable: Vec<Worker> = Vec::new();
    let mut had_live = false;
    // Liveness for the whole scope comes from one `list-panes -a` per socket,
    // not a `session_live` fork per target: the send re-checks the pane in
    // `locate` anyway, so this pre-scan only decides who is worth queueing and
    // which dead names to report. A socket that cannot be listed reads as "no
    // live pane", which is what `session_live` returned for it too.
    let mut live_panes: std::collections::HashMap<String, Vec<(Box<str>, bool)>> =
        std::collections::HashMap::new();
    for w in &all {
        if !in_scope(scope, w) || excluded.contains(&*w.name) {
            continue;
        }
        let socket = tmux_for(w).socket;
        if !live_panes.contains_key(&socket) {
            let listed = Tmux::new(&socket)
                .panes_state()
                .map(|rows| {
                    rows.into_iter()
                        .map(|(session, pane)| (session.into_boxed_str(), !pane.dead))
                        .collect()
                })
                .unwrap_or_default();
            live_panes.insert(socket, listed);
        }
    }
    for w in all {
        if !in_scope(scope, &w) || excluded.contains(&*w.name) {
            continue;
        }
        had_live = true;
        let socket = tmux_for(&w).socket;
        let live = live_panes
            .get(&socket)
            .is_some_and(|rows| rows.iter().any(|(session, up)| *up && &**session == &*w.session));
        if !live {
            failed.push(format!("{}: not running", w.name));
        } else {
            sendable.push(w);
        }
    }

    if scoped && !had_live {
        return Err(format!("no worker matches {}", scope_label(scope)));
    }
    if sendable.is_empty() {
        if scoped {
            // Every match was the caller chain or dead: for the caller the
            // scope is a self-addressed loop, and an entirely-dead scope
            // reads like a clean join the same way an empty one does.
            return Err(format!("no worker matches {}", scope_label(scope)));
        }
        return Ok(BroadcastResult { delivered, failed });
    }
    // At most 8 threads and never more than the target count.
    let threads = sendable.len().min(8);
    let queue = std::sync::Mutex::new(sendable);
    let results: Vec<(Box<str>, Result<Worker, String>)> = {
        let collected = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| loop {
                    // One target at a time per thread: the queue, not the
                    // thread count, decides who sends next.
                    let next = {
                        let mut q = queue.lock().unwrap();
                        q.pop().map(|w| {
                            let from = caller.to_string();
                            (w, from)
                        })
                    };
                    let Some((w, from)) = next else { break };
                    let outcome = send_as(root, &w.name, &from, message);
                    collected.lock().unwrap().push((w.name.clone(), outcome));
                });
            }
        });
        collected.into_inner().unwrap()
    };
    for (name, outcome) in results {
        match outcome {
            Ok(_) => delivered.push(name.to_string()),
            Err(e) => failed.push(format!("{}: {}", name, e)),
        }
    }
    delivered.sort();
    failed.sort();
    Ok(BroadcastResult { delivered, failed })
}

/// Poll the shared Prime daemon for the session this worker just created.
/// Discovery is bounded to ten seconds. Ambiguity is not resolved by picking a
/// row: the record stays without identity and a later refresh can retry.
fn discover_prime_identity(
    root: &Path,
    harness: &crate::config::Harness,
    agent: &Worker,
) -> (Option<(PathBuf, String)>, Option<String>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshot = crate::prime::snapshot_fresh(harness);
        if let Some(error) = snapshot.error.clone() {
            return (
                None,
                Some(format!(
                    "{} has no recorded Prime session yet: {}",
                    display_safe(&agent.name, false),
                    display_safe(&error, false)
                )),
            );
        }
        let claimed = claimed_prime_ids(root, &agent.name);
        match snapshot.discover(agent, agent.updated, &claimed) {
            crate::prime::Discovery::Found {
                session_id,
                session_file,
            } => return (Some((session_file, session_id)), None),
            crate::prime::Discovery::Ambiguous => {
                return (
                    None,
                    Some(format!(
                        "{}: several Prime sessions match; refusing to guess",
                        display_safe(&agent.name, false)
                    )),
                )
            }
            crate::prime::Discovery::None => {}
        }
        if std::time::Instant::now() >= deadline {
            return (
                None,
                Some(format!(
                    "{}: Prime session not discovered within 10s; will retry on refresh",
                    display_safe(&agent.name, false)
                )),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Prime ids already owned by other mx records. They must not be assigned to a
/// new worker in the same cwd.
pub fn claimed_prime_ids(root: &Path, exclude: &str) -> std::collections::HashSet<String> {
    let mut claimed = std::collections::HashSet::new();
    if let Ok(workers) = crate::registry::list(root) {
        for worker in workers.iter().filter(|w| &*w.name != exclude) {
            if let Some(id) = &worker.prime_session_id {
                claimed.insert(id.to_string());
            }
            if let Some(file) = &worker.prime_session_file {
                claimed.insert(file.to_string_lossy().to_string());
            }
        }
    }
    claimed
}

/// Passive identity discovery during status refreshes. It only fills records
/// that were left ambiguous at spawn, and never overwrites an existing id.
pub fn adopt_prime_identities(
    root: &Path,
    cfg: &Config,
    workers: &mut [Worker],
    snapshots: &std::collections::HashMap<String, crate::prime::Snapshot>,
) {
    let mut claimed = claimed_prime_ids(root, "");
    for worker in workers.iter() {
        if let Some(id) = &worker.prime_session_id {
            claimed.insert(id.to_string());
        }
        if let Some(file) = &worker.prime_session_file {
            claimed.insert(file.to_string_lossy().to_string());
        }
    }
    for worker in workers.iter_mut() {
        if !is_prime_harness(&worker.harness) {
            continue;
        }
        // Each alias can point at a different daemon. Adopting an id from
        // another installation roster would attach the wrong transcript.
        let Some(snapshot) = snapshots.get(&*worker.harness) else {
            continue;
        };
        if worker.prime_session_id.is_some() {
            continue;
        }
        // Keep the current record out of the claimed set: it has no identity
        // yet, but a stale file from an older failed attempt may still exist.
        if let Some(existing) = &worker.prime_session_file {
            claimed.remove(&existing.to_string_lossy().to_string());
        }
        if let crate::prime::Discovery::Found {
            session_id,
            session_file,
        } = snapshot.discover(worker, worker.updated, &claimed)
        {
            // Read-modify-write under the registry lock. Saving the stale
            // slice entry could resurrect a record removed by kill --forget or
            // overwrite a concurrent status/task update.
            let _lock = match crate::registry::lock(root) {
                Ok(lock) => lock,
                Err(_) => continue,
            };
            let Ok(Some(mut current)) = crate::registry::find(root, &worker.name) else {
                continue;
            };
            // Another refresh may have adopted an identity while this one was
            // deciding; never overwrite a durable identity.
            if current.prime_session_id.is_some() {
                worker.prime_session_file = current.prime_session_file.clone();
                worker.prime_session_id = current.prime_session_id.clone();
                continue;
            }
            current.prime_session_file = Some(session_file.clone().into());
            current.prime_session_id = Some(session_id.clone().into());
            if crate::registry::save(root, &current).is_err() {
                continue;
            }
            worker.prime_session_file = Some(session_file.clone().into());
            worker.prime_session_id = Some(session_id.clone().into());
            claimed.insert(session_id);
            claimed.insert(session_file.to_string_lossy().to_string());
        }
    }
    let _ = cfg;
}

/// What a restart may replace. `None`/`false` keeps the recorded value.
pub struct RestartOptions {
    pub fresh: bool,
    pub mx_tools: Option<String>,
    pub model: Option<String>,
}

pub fn restart(root: &Path, cfg: &Config, name: &str, fresh: bool) -> Result<Worker, String> {
    let options = RestartOptions {
        fresh,
        mx_tools: None,
        model: None,
    };
    restart_with(root, cfg, name, options)
}

/// Restart a worker with the requested replacements. An omitted option keeps
/// the recorded value; a failure leaves the live harness running.
pub fn restart_with(
    root: &Path,
    cfg: &Config,
    name: &str,
    options: RestartOptions,
) -> Result<Worker, String> {
    let RestartOptions {
        fresh,
        mx_tools,
        model,
    } = options;
    let lock = crate::registry::lock(root)?;
    let original = crate::registry::find(root, name)?.ok_or_else(|| unknown_worker_error(name))?;
    let mut candidate = original.clone();
    if let Some(spec) = mx_tools {
        let policy = crate::policy::ToolPolicy::parse(&spec)?;
        candidate.mx_tools = if policy.is_unrestricted() {
            None
        } else {
            Some(policy.names().iter().map(|n| n.to_string()).collect())
        };
    }
    // Validate everything that can fail before stopping a live harness. A
    // failed restart must leave the worker running and its record untouched.
    if !candidate.dir.is_dir() {
        return Err(format!(
            "working directory no longer exists: {}",
            display_safe(&candidate.dir.display().to_string(), false)
        ));
    }
    if cfg.harness(&candidate.harness).is_none() {
        return Err(format!(
            "harness `{}` is no longer configured; edit .mx/config.toml",
            display_safe(&candidate.harness, false)
        ));
    }
    if let Some(model) = model {
        let harness = cfg
            .harness(&candidate.harness)
            .expect("harness checked above");
        if harness.model_args.is_empty() {
            return Err(format!(
                "harness `{}` has no model_args; it cannot take --model",
                display_safe(&candidate.harness, false)
            ));
        }
        candidate.model = model.trim().into();
    }
    let inherited = inherited_tools(root, &candidate.parent)?;
    let requested = policy_for_record(&candidate);
    if !requested.is_subset_of(&inherited) {
        return Err(format!(
            "tool policy `{}` widens what this worker's parent allows (allowed: {})",
            display_safe(&requested.spec(), false),
            display_safe(&inherited.describe(), false)
        ));
    }
    let target = tmux_for(&candidate);
    // Run the spawn hook before the kill: a refusal or timeout must leave the
    // live harness running, not a dead session with a restored record. Build
    // the request the hook expects from the record being restarted.
    let hook_request = SpawnRequest {
        name: candidate.name.to_string(),
        harness: candidate.harness.to_string(),
        dir: Some(candidate.dir.to_path_buf()),
        resume: true,
        fresh,
        parent: Some(candidate.parent.to_string()),
        model: candidate.model.to_string(),
        ..SpawnRequest::default()
    };
    let hook_args = spawn_hook_args_for(cfg, root, &target.socket, &hook_request)?;
    match target.session_state(&candidate.session) {
        Ok(true) => target.kill_session(&candidate.session)?,
        Ok(false) => {}
        Err(e) => {
            return Err(format!(
                "cannot check tmux session `{}`: {}",
                display_safe(&candidate.session, false),
                display_safe(&e, false)
            ))
        }
    }
    // Do not hold the flock through respawn's Prime discovery. The expected
    // record comparison makes the gap safe against a concurrent spawn.
    drop(lock);
    let result = respawn_record(root, cfg, &target, &candidate, true, fresh, Some(&original), hook_args);
    if result.is_err() {
        // Never persist a policy change from a restart that failed,
        // and never overwrite a record another process created in the gap.
        let _lock = crate::registry::lock(root)?;
        if crate::registry::find(root, &original.name)?.is_none() {
            let _ = crate::registry::save(root, &original);
        }
    }
    result
}

/// Recompute statuses from tmux snapshots and, when a config is given, the
/// Prime daemon roster. The CLI, the dashboard and the MCP server all call
/// this, so the same record does not read "running" on one surface and
/// "exited" on another.
pub fn refresh_statuses(
    root: &Path,
    cfg: Option<&Config>,
    workers: &mut [Worker],
    complete: bool,
) -> (Option<String>, std::collections::HashMap<String, u64>) {
    let (warning, activity, _panes) = refresh_statuses_full(root, cfg, workers, complete);
    (warning, activity)
}

/// Like [`refresh_statuses`], but also hands back the per-socket pane snapshot
/// it already built. A caller that needs liveness (the `wait` loop) reuses it
/// instead of forking a second `list-panes -a` per socket.
pub(crate) fn refresh_statuses_full(
    root: &Path,
    cfg: Option<&Config>,
    workers: &mut [Worker],
    complete: bool,
) -> (
    Option<String>,
    std::collections::HashMap<String, u64>,
    std::collections::HashMap<String, std::collections::HashMap<Box<str>, Pane>>,
) {
    use std::collections::{HashMap, HashSet};
    // A worker may report through a writable status channel when its record
    // is read-only to it. Merge those reports before computing anything.
    // The caller already holds the records, so merging in place avoids a
    // second full registry parse on every refresh.
    crate::registry::merge_status_channels_into(root, workers, complete);
    // A worker may queue outbound messages beside its OUTBOX; deliver
    // them now that the caller has the records to validate the recipient.
    crate::messages::drain_maildrops(root, workers, complete);
    // A pending worker nobody answered stops being pending once its deadline
    // passes; without this the record waits forever and `wait` blocks on it.
    if let Some(cfg) = cfg {
        sweep_approvals(root, cfg, workers);
    }
    // Query each recorded server once. A record with an empty socket is the
    // pre-migration shared server, not whatever socket this process resolved.
    let mut sockets: Vec<String> = workers.iter().map(|w| tmux_for(w).socket).collect();
    sockets.sort();
    sockets.dedup();
    let mut panes_by_socket: HashMap<String, Vec<(String, crate::tmux::PaneInfo)>> = HashMap::new();
    let mut unavailable: HashSet<String> = HashSet::new();
    let mut tmux_warning = None;
    for socket in sockets {
        match Tmux::new(&socket).panes_state() {
            Ok(panes) => {
                panes_by_socket.insert(socket, panes);
            }
            Err(e) => {
                unavailable.insert(socket.clone());
                if tmux_warning.is_none() {
                    tmux_warning = Some(format!(
                        "tmux sessions on `{}` unavailable: {}",
                        display_safe(&socket, false),
                        display_safe(&e, false)
                    ));
                }
            }
        }
    }
    // Session -> pane, per server. One map replaces the old present/live
    // pair and carries the activity stamp the liveness rules need, so the
    // per-worker pass below is a hash hit instead of a rescan.
    let mut panes: HashMap<String, HashMap<Box<str>, Pane>> = HashMap::new();
    for (socket, listed) in panes_by_socket {
        let mut by_session = HashMap::with_capacity(listed.len());
        for (session, pane) in listed {
            by_session.insert(
                session.into(),
                Pane {
                    alive: !pane.dead,
                    activity: pane.activity,
                    command: pane.command.into(),
                },
            );
        }
        panes.insert(socket, by_session);
    }
    // One snapshot per harness: an alias may point at a different daemon
    // than the built-in Prime one, so a single roster reads the wrong one.
    let mut prime_snapshots: HashMap<String, crate::prime::Snapshot> = HashMap::new();
    let mut warning = tmux_warning;
    if let Some(cfg) = cfg {
        let mut harnesses: Vec<String> = workers
            .iter()
            .filter(|w| is_prime_harness(&w.harness))
            .map(|w| w.harness.to_string())
            .collect();
        harnesses.sort();
        harnesses.dedup();
        for name in harnesses {
            let Some(snapshot) = prime_snapshot(cfg, &name) else {
                continue;
            };
            if warning.is_none() {
                warning = crate::prime::warning_once(&snapshot);
            }
            prime_snapshots.insert(name, snapshot);
        }
        // Nothing to adopt without a roster, and that call re-lists the whole
        // registry: skip it for projects with no Prime worker at all.
        if !prime_snapshots.is_empty() {
            adopt_prime_identities(root, cfg, workers, &prime_snapshots);
        }
    }
    let now = crate::util::now_secs();
    for worker in workers.iter_mut() {
        let socket = tmux_for(worker).socket;
        let pane = panes.get(&*socket).and_then(|by| by.get(&*worker.session));
        // A plugin named after the harness owns this worker's status: its hook
        // answers with the status and the pane pass below is skipped. It runs
        // before the tmux check, because a plugin that owns status must still
        // answer when the server is unreachable. A hook that cannot answer
        // warns once and leaves the usual source in place.
        if &*worker.status != "pending" && !is_terminal_status(&worker.status) {
            let hook = cfg.and_then(|cfg| {
                harness_hook(cfg, &worker.harness, |h| h.status.is_some())
            });
            if let Some(plugin) = hook {
                let policy = crate::policy::ToolPolicy::all();
                let ctx = crate::harness::HarnessCtx {
                    worker: &worker.name,
                    parent: &worker.parent,
                    root,
                    dir: &worker.dir,
                    socket: &socket,
                    policy: &policy,
                    session: &worker.session,
                    resume: false,
                    fresh: false,
                };
                match status_hook_status(plugin, &ctx) {
                    Ok(status) => {
                        worker.status = status.into();
                        set_health(worker, pane, now);
                        continue;
                    }
                    Err(e) => warn_status_hook_once(&plugin.name, &e),
                }
            }
        }
        if unavailable.contains(&socket) {
            // An unreachable tmux server is unknown, not exited.
            worker.health = Health::Unknown;
            worker.last_output_secs = None;
            continue;
        }
        let pane_live = pane.is_some_and(|pane| pane.alive);
        let session_present = pane.is_some();
        if needs_prime_roster(worker) && !is_terminal_status(&worker.status) {
            if let Some(snapshot) = prime_snapshots
                .get(&*worker.harness)
                .filter(|snapshot| snapshot.error.is_none())
            {
                if crate::prime::has_identity(worker) {
                    if let Some(status) = snapshot.status_for(worker, pane_live) {
                        // The daemon owns a Prime session's status; the pane
                        // only decides liveness.
                        worker.status = status.as_str().into();
                        set_health(worker, pane, now);
                        continue;
                    }
                }
            }
        }
        // A pending worker has no session yet, and must not be turned into
        // `exited` by the pass that judges panes: only approve or deny moves
        // it, and deny is the deadline's job.
        let pending = &*worker.status == "pending";
        if !session_present {
            if !pending && !is_terminal_status(&worker.status) {
                worker.status = "exited".into();
            }
            set_health(worker, pane, now);
            continue;
        }
        if !pane_live {
            if !pending && !is_terminal_status(&worker.status) {
                worker.status = "exited".into();
            }
        } else if &*worker.status == "exited" {
            worker.status = "waiting".into();
        }
        set_health(worker, pane, now);
        // After the health pass (so a terminal verdict is not overwritten),
        // give a wedged turn a bounded retry before declaring it failed.
        maybe_retry_turn_failure(root, worker, pane, now, cfg);
    }
    // Derive the idle visibility signal last, so it sees the activity clock
    // `set_health` just refreshed. Nothing here is persisted: `status` stays
    // `running` and only `status_label` reads `idle` to surface `waiting`.
    let idle_timeout_secs = cfg.map(|c| c.general.idle_timeout_secs).unwrap_or(0);
    for worker in workers.iter_mut() {
        worker.idle = is_idle(worker, idle_timeout_secs, now);
    }
    let activity = pane_activity(workers, &panes);
    (warning, activity, panes)
}

/// `window_activity` per session, taken from the same `list-panes -a` sweep
/// the status pass already makes, so the dashboard preview reads a stamp
/// without forking `display-message` of its own.
fn pane_activity(
    workers: &[Worker],
    panes: &std::collections::HashMap<String, std::collections::HashMap<Box<str>, Pane>>,
) -> std::collections::HashMap<String, u64> {
    let mut activity = std::collections::HashMap::with_capacity(workers.len());
    for worker in workers {
        let socket = tmux_for(worker).socket;
        let Some(stamp) = panes
            .get(&*socket)
            .and_then(|by| by.get(&*worker.session))
            .map(|pane| pane.activity)
        else {
            continue;
        };
        activity.insert(worker.session.to_string(), stamp);
    }
    activity
}

/// Load the Prime roster for a worker's own harness. Two aliases can point
/// at two different daemons, so a single snapshot for the whole project
/// would read (and later stop) the wrong installation.
pub fn prime_snapshot(cfg: &Config, harness_name: &str) -> Option<crate::prime::Snapshot> {
    let harness = cfg.harness(harness_name)?;
    Some(crate::prime::snapshot(harness))
}

/// Recreate a worker from its saved record, without touching a live session.
/// Used by restart and by restore after a reboot.
#[allow(clippy::too_many_arguments)]
fn respawn_record(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    old: &Worker,
    resume: bool,
    fresh: bool,
    expected: Option<&Worker>,
    hook_args: Option<Vec<String>>,
) -> Result<Worker, String> {
    // Hold the lock for the expected-record check and the removal. `spawn`
    // re-checks duplicates itself, so the lock can be released before its
    // Prime discovery rather than blocking every writer for up to ten seconds.
    let lock = crate::registry::lock(root)?;
    // Restore passes the snapshot it listed. If another process changed or
    // forgot the record in the meantime, do not resurrect the stale copy.
    // Compare the full record: `updated` has one-second granularity, so a
    // concurrent forget+spawn in the same second could otherwise look equal.
    if let Some(expected) = expected {
        let unchanged = crate::registry::find(root, &old.name)?.is_some_and(|current| {
            crate::registry::to_json(&current) == crate::registry::to_json(expected)
        });
        if !unchanged {
            return Err(format!(
                "worker `{}` changed while restoring; left it alone",
                display_safe(&old.name, false)
            ));
        }
    }
    // Validate everything before removing the record. Failing afterwards would
    // leave the user with neither a process nor usable metadata.
    if !old.dir.is_dir() {
        return Err(format!(
            "working directory no longer exists: {}",
            display_safe(&old.dir.display().to_string(), false)
        ));
    }
    let harness = cfg.harness(&old.harness).ok_or_else(|| {
        format!(
            "harness `{}` is no longer configured; edit .mx/config.toml",
            display_safe(&old.harness, false)
        )
    })?;
    let kind = crate::harness::HarnessKind::from_name(&harness.name);
    let prime_resume = !fresh
        && is_prime_harness(&harness.name)
        && old
            .prime_session_file
            .as_ref()
            .is_some_and(|file| file.is_file());
    // spawn refuses duplicate records, so free the slot first.
    crate::registry::remove(root, &old.name)?;
    drop(lock);
    let result = spawn(
        root,
        cfg,
        tmux,
        SpawnRequest {
            name: old.name.to_string(),
            harness: harness.name.clone(),
            // A resumed conversation already contains the original task;
            // sending it again would duplicate the prompt. That covers OMP,
            // Prime, and any harness whose configured `resume_args` replace the
            // prompt. The typed harnesses are handled after the session starts:
            // they keep the task in the record for the dashboard but nothing is
            // typed again.
            task: if resume
                && !fresh
                && !kind.retypes_task_on_resume()
                && (kind.is_omp()
                    || prime_resume
                    // Prime is excluded: its fallback to a fresh launch must
                    // keep the task.
                    || (kind.status_source() != crate::harness::StatusSource::PrimeRoster
                        && !harness.resume_args.is_empty()))
            {
                String::new()
            } else {
                old.task.to_string()
            },
            dir: Some(old.dir.to_path_buf()),
            resume,
            fresh,
            created: Some(old.created),
            orchestrator: Some(old.orchestrator.to_string()),
            parent: Some(old.parent.to_string()),
            prime_session_file: if prime_resume {
                old.prime_session_file.clone().map(PathBuf::from)
            } else {
                None
            },
            prime_session_id: if prime_resume {
                old.prime_session_id.clone().map(|id| id.to_string())
            } else {
                None
            },
            // Restart and restore keep the recorded restrictions. Go through
            // `spec()` so an empty allowlist becomes `none` instead of the
            // empty string, which every consumer reads as unrestricted.
            mx_tools: Some(match old.mx_tools.as_ref() {
                Some(names) => crate::policy::ToolPolicy::from_names(names.iter().cloned()).spec(),
                // `None` means unrestricted. Passing `None` here would mean
                // "inherit from the parent" and silently narrow a worker.
                None => "all".to_string(),
            }),
            objective: old.objective.to_string(),
            model: old.model.to_string(),
            memory_mb: None,
            pending: false,
            approve_timeout_secs: 0,
            hook_args,
        },
    );
    match result {
        Ok(mut spawned) => {
            // Resume deliberately sends no prompt, but the record must keep
            // the original task so the dashboard and `list --json` remain
            // useful after the restart. Re-read under the lock: a concurrent
            // kill --forget must not be undone by this metadata fixup.
            if spawned.agent.task != old.task {
                let _lock = crate::registry::lock(root)?;
                if let Some(mut current) = crate::registry::find(root, &spawned.agent.name)? {
                    if current.created == spawned.agent.created
                        && current.session == spawned.agent.session
                        && !is_terminal_status(&current.status)
                    {
                        current.task = old.task.clone();
                        crate::registry::save(root, &current)?;
                        spawned.agent.task = old.task.clone();
                    }
                }
            }
            Ok(spawned.agent)
        }
        Err(e) => {
            // Restore the old record only if the slot is still free. A
            // concurrent spawn in the gap owns the name now.
            if crate::registry::find(root, &old.name)?.is_none() {
                let _ = crate::registry::save(root, old);
            }
            Err(e)
        }
    }
}

pub struct Restored {
    pub name: String,
    pub result: Result<String, String>,
}

/// Recreate every worker whose tmux session vanished, parents first, so a
/// reboot can be recovered from the state directory alone.
pub fn restore(root: &Path, cfg: &Config) -> Result<Vec<Restored>, String> {
    // `list` is already in tree order, so parents still come before children.
    // Sorting by the stored depth broke that for legacy records (depth 0).
    let workers = crate::registry::list(root)?;
    let mut out = Vec::new();
    for worker in workers {
        if matches!(&*worker.status, "killed" | "done" | "paused") {
            continue;
        }
        let handle = tmux_for(&worker);
        match handle.session_state(&worker.session) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => {
                out.push(Restored {
                    name: worker.name.to_string(),
                    result: Err(format!(
                        "cannot check tmux session `{}`: {}",
                        display_safe(&worker.session, false),
                        display_safe(&e, false)
                    )),
                });
                continue;
            }
        }
        // Re-read under the lock: a record that changed or was forgotten
        // while this loop was running must not be respawned from a stale copy.
        let current = {
            let _lock = crate::registry::lock(root)?;
            match crate::registry::find(root, &worker.name)? {
                Some(current)
                    if crate::registry::to_json(&current) == crate::registry::to_json(&worker) =>
                {
                    current
                }
                _ => continue,
            }
        };
        if matches!(&*current.status, "killed" | "done" | "paused") {
            continue;
        }
        let result =
            respawn_record(root, cfg, &handle, &current, true, false, Some(&current), None).map(|w| {
                format!(
                    "{} ({})",
                    display_safe(&w.name, false),
                    display_safe(&w.session, false)
                )
            });
        out.push(Restored {
            name: current.name.to_string(),
            result,
        });
    }
    Ok(out)
}

/// Refuse a kill that would close the session this process runs in.
///
/// A worker that closes its own session - or an ancestor's, which takes the
/// whole subtree with it - dies before it can report, so the parent waits out
/// its timeout and gets no result at all. The caller comes from
/// [`caller_identity`], so unsetting MX_WORKER does not turn the guard off.
/// `force` is the explicit override, for a caller that really means it.
fn check_self_kill(
    root: &Path,
    subtree: &[Worker],
    target: &str,
    force: bool,
) -> Result<(), String> {
    if force {
        return Ok(());
    }
    let Some(caller) = caller_identity(root) else {
        return Ok(());
    };
    let Some(hit) = subtree.iter().find(|w| w.name.as_ref() == caller) else {
        return Ok(());
    };
    let hint = "finish with `mx worker submit-result` or `mx worker status done` and let \
                your parent close the session"
        .to_string();
    if hit.name.as_ref() == target {
        return Err(format!(
            "refusing to close `{}`: this process runs inside that worker's session, so it \\
             would die before reporting; {} (`mx worker kill {} --force` overrides)",
            display_safe(target, false),
            hint,
            display_safe(target, false),
        ));
    }
    Err(format!(
        "refusing to close `{}`: this worker (`{}`) is inside its subtree, so the kill would \\
         take this session with it; {} (`mx worker kill {} --force` overrides)",
        display_safe(target, false),
        display_safe(&hit.name, false),
        hint,
        display_safe(target, false),
    ))
}

/// Close a worker's session, and its whole subtree with it.
///
/// `force` overrides [`check_self_kill`]: a caller running inside the target's
/// session (or inside one of its descendants) is refused by default.
pub fn kill(
    root: &Path,
    tmux: &dyn crate::backend::Backend,
    name: &str,
    forget: bool,
    force: bool,
) -> Result<(), String> {
    // The read-check-write sequence must be atomic with respect to a spawn of
    // the same name (and with respect to another kill or status change).
    let _lock = crate::registry::lock(root)?;
    let target = match crate::registry::find(root, name)? {
        Some(worker) => worker,
        // A corrupt state file makes the worker invisible. `--forget` must
        // still be able to clean it up by its derived filename.
        None if forget => {
            // A crash can leave a tmux session without a record. Close the
            // session name spawn would have derived on this server.
            if let Ok(cfg) = Config::load(root) {
                let session = session_name(&cfg, &session_slug(name.trim(), 36));
                if let Ok(true) = tmux.session_state(&session) {
                    let _ = tmux.kill_session(&session);
                }
            }
            crate::registry::remove(root, name)?;
            // Also clean the cursors: the record this worker owned is gone.
            crate::inbox::remove_cursor(root, name)?;
            crate::messages::forget(root, name)?;
            return Ok(());
        }
        None => return Err(unknown_worker_error(name)),
    };
    // Children are separate tmux sessions and separate records. Closing a
    // parent without them would leave orphans that keep running and keep
    // reporting to a worker that no longer exists.
    let mut subtree = descendants(root, name)?;
    subtree.push(target);
    check_self_kill(root, &subtree, name, force)?;
    // Resolve the Prime roster once for the whole subtree. A shared daemon is
    // queried freshly: kill must not act on an active id cached two seconds
    // ago, especially after a resume changed that id.
    let needs_prime = subtree.iter().any(needs_prime_roster);
    // One fresh snapshot per distinct harness: alias `prime-fast` may point
    // at a different daemon than the built-in `prime`, so selecting the
    // first Prime-like record stopped the wrong installation.
    let mut prime: std::collections::HashMap<
        String,
        (crate::config::Harness, crate::prime::Snapshot),
    > = std::collections::HashMap::new();
    if needs_prime {
        let cfg = Config::load(root)?;
        for worker in subtree.iter().filter(|w| needs_prime_roster(w)) {
            if prime.contains_key(&*worker.harness) {
                continue;
            }
            let harness = cfg.harness(&worker.harness).ok_or_else(|| {
                format!(
                    "Prime harness `{}` is no longer configured",
                    display_safe(&worker.harness, false)
                )
            })?;
            let snapshot = crate::prime::load(harness);
            prime.insert(worker.harness.to_string(), (harness.clone(), snapshot));
        }
    }
    for worker in subtree {
        if needs_prime_roster(&worker) {
            let (harness, snapshot) = prime
                .get(&*worker.harness)
                .expect("Prime roster loaded for this worker harness");
            if !snapshot.resident_ready {
                // The daemon's socket is gone (or its roster is unreadable), so
                // there is no session left to stop. That must not strand the
                // pane and the record: the reap below is the only handle the
                // user has on a worker whose Prime side is already gone.
                let error = snapshot
                    .error
                    .clone()
                    .unwrap_or_else(|| "sessions --json failed".to_string());
                crate::log::warning(
                    "worker kill",
                    &format!(
                        "cannot resolve {}'s Prime session before stop: {}; closing the pane and record anyway",
                        display_safe(&worker.name, false),
                        display_safe(&error, false)
                    ),
                );
            } else if let Some(active_id) = snapshot.active_session_id(&worker) {
                // If stop fails, leave both the pane and the record intact so
                // the user can retry instead of losing the only handle on a
                // still-running Prime agent.
                crate::prime::stop(harness, active_id).map_err(|e| {
                    format!(
                        "cannot stop {}'s Prime session: {} (pane and record kept)",
                        display_safe(&worker.name, false),
                        display_safe(&e, false)
                    )
                })?;
            }
        }
        let handle = tmux_for(&worker);
        match handle.session_state(&worker.session) {
            Ok(true) => handle.kill_session(&worker.session)?,
            Ok(false) => {}
            Err(e) => {
                return Err(format!(
                    "cannot check tmux session `{}`: {}",
                    display_safe(&worker.session, false),
                    display_safe(&e, false)
                ))
            }
        }
        // A status report that raced the kill must not resurrect a live
        // status on the next refresh.
        let _ = std::fs::remove_file(crate::registry::status_channel(root, &worker.name));
        if forget {
            crate::registry::remove(root, &worker.name)?;
            // The record is gone, so its inbox cursor would be an orphan:
            // a later worker reusing the name must start from a clean slate.
            crate::inbox::remove_cursor(root, &worker.name)?;
            crate::messages::forget(root, &worker.name)?;
            if crate::harness::HarnessKind::from_name(&worker.harness).is_omp() {
                // Keep the transcript on plain kill so restart can resume it,
                // but a forgotten worker must not leak a conversation into a
                // future worker that reuses the session name.
                let _ =
                    std::fs::remove_dir_all(crate::harness::omp_session_dir(root, &worker.session));
            }
        } else {
            let mut worker = worker;
            worker.status = "killed".into();
            worker.updated = crate::util::now_secs();
            crate::registry::save(root, &worker)?;
        }
    }
    Ok(())
}

pub fn kill_with_list(
    all: &[Worker],
    root: &Path,
    tmux: &dyn crate::backend::Backend,
    name: &str,
    forget: bool,
    force: bool,
) -> Result<(), String> {
    // The read-check-write sequence must be atomic with respect to a spawn of
    // the same name (and with respect to another kill or status change).
    let _lock = crate::registry::lock(root)?;
    let target = match all.iter().find(|w| &*w.name == name).cloned() {
        Some(worker) => worker,
        // A corrupt state file makes the worker invisible. `--forget` must
        // still be able to clean it up by its derived filename.
        None if forget => {
            // A crash can leave a tmux session without a record. Close the
            // session name spawn would have derived on this server.
            if let Ok(cfg) = Config::load(root) {
                let session = session_name(&cfg, &session_slug(name.trim(), 36));
                if let Ok(true) = tmux.session_state(&session) {
                    let _ = tmux.kill_session(&session);
                }
            }
            crate::registry::remove(root, name)?;
            // Also clean the cursors: the record this worker owned is gone.
            crate::inbox::remove_cursor(root, name)?;
            crate::messages::forget(root, name)?;
            return Ok(());
        }
        None => return Err(unknown_worker_error(name)),
    };
    // Children are separate tmux sessions and separate records. Closing a
    // parent without them would leave orphans that keep running and keep
    // reporting to a worker that no longer exists.
    let mut subtree = descendants_from(all, name);
    subtree.push(target);
    check_self_kill(root, &subtree, name, force)?;
    // Resolve the Prime roster once for the whole subtree. A shared daemon is
    // queried freshly: kill must not act on an active id cached two seconds
    // ago, especially after a resume changed that id.
    let needs_prime = subtree.iter().any(needs_prime_roster);
    // One fresh snapshot per distinct harness: alias `prime-fast` may point
    // at a different daemon than the built-in `prime`, so selecting the
    // first Prime-like record stopped the wrong installation.
    let mut prime: std::collections::HashMap<
        String,
        (crate::config::Harness, crate::prime::Snapshot),
    > = std::collections::HashMap::new();
    if needs_prime {
        let cfg = Config::load(root)?;
        for worker in subtree.iter().filter(|w| needs_prime_roster(w)) {
            if prime.contains_key(&*worker.harness) {
                continue;
            }
            let harness = cfg.harness(&worker.harness).ok_or_else(|| {
                format!(
                    "Prime harness `{}` is no longer configured",
                    display_safe(&worker.harness, false)
                )
            })?;
            let snapshot = crate::prime::load(harness);
            prime.insert(worker.harness.to_string(), (harness.clone(), snapshot));
        }
    }
    for worker in subtree {
        if needs_prime_roster(&worker) {
            let (harness, snapshot) = prime
                .get(&*worker.harness)
                .expect("Prime roster loaded for this worker harness");
            if !snapshot.resident_ready {
                // The daemon's socket is gone (or its roster is unreadable), so
                // there is no session left to stop. That must not strand the
                // pane and the record: the reap below is the only handle the
                // user has on a worker whose Prime side is already gone.
                let error = snapshot
                    .error
                    .clone()
                    .unwrap_or_else(|| "sessions --json failed".to_string());
                crate::log::warning(
                    "worker kill",
                    &format!(
                        "cannot resolve {}'s Prime session before stop: {}; closing the pane and record anyway",
                        display_safe(&worker.name, false),
                        display_safe(&error, false)
                    ),
                );
            } else if let Some(active_id) = snapshot.active_session_id(&worker) {
                // If stop fails, leave both the pane and the record intact so
                // the user can retry instead of losing the only handle on a
                // still-running Prime agent.
                crate::prime::stop(harness, active_id).map_err(|e| {
                    format!(
                        "cannot stop {}'s Prime session: {} (pane and record kept)",
                        display_safe(&worker.name, false),
                        display_safe(&e, false)
                    )
                })?;
            }
        }
        let handle = tmux_for(&worker);
        match handle.session_state(&worker.session) {
            Ok(true) => handle.kill_session(&worker.session)?,
            Ok(false) => {}
            Err(e) => {
                return Err(format!(
                    "cannot check tmux session `{}`: {}",
                    display_safe(&worker.session, false),
                    display_safe(&e, false)
                ))
            }
        }
        // A status report that raced the kill must not resurrect a live
        // status on the next refresh.
        let _ = std::fs::remove_file(crate::registry::status_channel(root, &worker.name));
        if forget {
            crate::registry::remove(root, &worker.name)?;
            // The record is gone, so its inbox cursor would be an orphan:
            // a later worker reusing the name must start from a clean slate.
            crate::inbox::remove_cursor(root, &worker.name)?;
            crate::messages::forget(root, &worker.name)?;
            if crate::harness::HarnessKind::from_name(&worker.harness).is_omp() {
                // Keep the transcript on plain kill so restart can resume it,
                // but a forgotten worker must not leak a conversation into a
                // future worker that reuses the session name.
                let _ =
                    std::fs::remove_dir_all(crate::harness::omp_session_dir(root, &worker.session));
            }
        } else {
            let mut worker = worker;
            worker.status = "killed".into();
            worker.updated = crate::util::now_secs();
            crate::registry::save(root, &worker)?;
        }
    }
    Ok(())
}

/// All workers below `name`, deepest first, based on the `parent` links.
pub fn descendants(root: &Path, name: &str) -> Result<Vec<Worker>, String> {
    fn walk(
        all: &[Worker],
        parent: &str,
        seen: &mut std::collections::HashSet<String>,
        out: &mut Vec<Worker>,
    ) {
        for worker in all.iter().filter(|w| &*w.parent == parent) {
            if !seen.insert(worker.name.to_string()) {
                continue;
            }
            walk(all, &worker.name, seen, out);
            out.push(worker.clone());
        }
    }
    let all = crate::registry::list(root)?;
    let mut seen = std::collections::HashSet::new();
    // Seed the target so a hand-edited parent cycle cannot add it twice.
    seen.insert(name.to_string());
    let mut found = Vec::new();
    walk(&all, name, &mut seen, &mut found);
    Ok(found)
}

pub fn descendants_from(all: &[Worker], name: &str) -> Vec<Worker> {
    fn walk(
        all: &[Worker],
        parent: &str,
        seen: &mut std::collections::HashSet<String>,
        out: &mut Vec<Worker>,
    ) {
        for worker in all.iter().filter(|w| &*w.parent == parent) {
            if !seen.insert(worker.name.to_string()) {
                continue;
            }
            walk(all, &worker.name, seen, out);
            out.push(worker.clone());
        }
    }
    let mut seen = std::collections::HashSet::new();
    // Seed the target so a hand-edited parent cycle cannot add it twice.
    seen.insert(name.to_string());
    let mut found = Vec::new();
    walk(all, name, &mut seen, &mut found);
    found
}
/// Who `wait` is watching, and how it decides a watcher is done.
///
/// `names` is an explicit list; `objective` and `parent` are selectors that
/// resolve against the live registry, so a worker spawned by someone else
/// while we wait joins the watch instead of being missed. `idle_settle` keeps
/// the output-stability heuristic: a harness that answered keeps its pane
/// alive, so its status never clears on its own and stable terminal output is
/// treated as finished after a short delay. An explicit scope (names,
/// objective or parent) turns it off, because a false join there reports live
/// workers as done. Even with the rule on, an idle worker is only an early end
/// to the wait: it stays in `pending`, never in `finished`, while its status
/// is still running.
#[derive(Debug, Clone)]
pub struct WaitRequest {
    pub names: Option<Vec<String>>,
    pub objective: String,
    pub parent: Option<String>,
    pub idle_settle: bool,
    pub timeout_secs: u64,
}

impl Default for WaitRequest {
    fn default() -> WaitRequest {
        WaitRequest {
            names: None,
            objective: String::new(),
            parent: None,
            idle_settle: true,
            timeout_secs: 45,
        }
    }
}

/// Wait for workers to finish. Shared by the MCP tool and `mx worker wait`,
/// so both surfaces behave identically.
pub fn wait(root: &Path, request: &WaitRequest) -> Result<String, String> {
    use std::collections::{HashMap, HashSet};
    let timeout = request.timeout_secs.clamp(1, 120);
    // An empty list means "all workers", matching the CLI and the tool schema.
    let names = request.names.clone().filter(|n| !n.is_empty());
    // A scoped wait: the selector resolves on every iteration, so a member
    // spawned while we wait is picked up rather than silently ignored.
    let objective = crate::objective::slug(&request.objective);
    let objective = if request.objective.trim().is_empty() {
        None
    } else {
        Some(objective)
    };
    let parent = request.parent.clone();
    let scoped = objective.is_some() || parent.is_some();
    let idle_settle = request.idle_settle;
    // Borrowed, not moved: the same fields are read again in the final
    // report and in the no-match error, and cloning them per iteration to
    // satisfy the closure would be waste.
    let selected = |w: &Worker| {
        if let Some(slug) = objective.as_ref() {
            if &*w.objective != slug.as_str() {
                return false;
            }
        }
        if let Some(parent) = parent.as_ref() {
            if &*w.parent != parent.as_str() {
                return false;
            }
        }
        names
            .as_ref()
            .map(|n| n.iter().any(|name| name.as_str() == &*w.name))
            .unwrap_or(true)
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
    let mut last_hash: HashMap<String, (u64, std::time::Instant)> = HashMap::new();
    // Waiting on a name that does not exist is a caller mistake, not a
    // reason to report a quiet success after the whole timeout.
    let known = crate::registry::list(root)?;
    // Requested names are validated against each fresh listing inside the
    // loop rather than against this snapshot: a worker spawned by someone
    // else while we wait is legitimate, and only a typo should fail. The
    // grace period keeps a real typo from burning the whole timeout, and an
    // unknown name still fails at the deadline if it never appears.
    let mut unknown: Vec<String> = Vec::new();
    if let Some(requested) = &names {
        for name in requested {
            if !known.iter().any(|w| &*w.name == name) {
                unknown.push(name.clone());
            }
        }
    }
    let started = std::time::Instant::now();
    // Only a Prime worker needs the config: a project with a broken config
    // must still be able to wait on its plain tmux workers.
    let wants_prime = |w: &Worker| needs_prime_roster(w) && selected(w);
    let prime_cfg = if known.iter().any(&wants_prime) {
        Some(Config::load(root)?)
    } else {
        None
    };
    // Snapshots are keyed by the worker harness: an alias may point at a
    // different daemon than the built-in `prime`.
    let mut prime_snapshots: HashMap<String, Option<crate::prime::Snapshot>> = HashMap::new();
    if let Some(cfg) = prime_cfg.as_ref() {
        for w in known.iter().filter(|w| wants_prime(w)) {
            prime_snapshots
                .entry(w.harness.to_string())
                .or_insert_with(|| prime_snapshot(cfg, &w.harness));
        }
    }
    let mut last_prime_state: HashMap<String, (String, std::time::Instant)> = HashMap::new();
    // The listing the previous pass produced. Handing it back lets the next
    // pass move unchanged records across instead of re-reading and re-parsing
    // every file; a record touched since is read again.
    let mut prev: Option<crate::registry::Listing> = None;
    loop {
        let crate::registry::Listing { pass, mut workers } =
            crate::registry::list_snapshot(root, prev.take())?;
        // Keep the final summary and the pending set on the same statuses the
        // dashboard and `list` show; a dead pane must not read "running". The
        // pane snapshot comes back too, so the liveness pass below does not
        // fork a second `list-panes -a` per socket.
        let (_, _, panes) = refresh_statuses_full(root, prime_cfg.as_ref(), &mut workers, true);
        if !unknown.is_empty() {
            unknown.retain(|name| !workers.iter().any(|w| &*w.name == name));
            if !unknown.is_empty() && started.elapsed() >= UNKNOWN_NAME_GRACE {
                return Err(unknown_wait_error(&unknown));
            }
        }
        let has_prime = workers.iter().any(&wants_prime);
        if has_prime {
            if let Some(cfg) = prime_cfg.as_ref() {
                for w in workers.iter().filter(|w| wants_prime(w)) {
                    prime_snapshots.insert(w.harness.to_string(), prime_snapshot(cfg, &w.harness));
                }
            }
        }
        // One pane snapshot per recorded socket. A transport failure is an
        // error, not an empty world that finishes every worker.
        let mut handles: HashMap<String, Tmux> = HashMap::new();
        for w in workers.iter().filter(|w| selected(w)) {
            let socket = tmux_for(w).socket;
            handles
                .entry(socket.clone())
                .or_insert_with(|| Tmux::new(&socket));
        }
        let mut alive: HashSet<(String, String)> = HashSet::new();
        for (socket, by_session) in &panes {
            for (session, pane) in by_session {
                if pane.alive {
                    alive.insert((socket.clone(), session.to_string()));
                }
            }
        }
        // A socket the status pass could not reach is a transport failure, not
        // an empty world: `refresh_statuses_full` leaves an unreachable socket
        // out of `panes`, so a selected worker on it must fail the wait rather
        // than read as finished.
        for w in workers.iter().filter(|w| selected(w)) {
            let socket = tmux_for(w).socket;
            if !panes.contains_key(&socket) {
                return Err(format!(
                    "cannot list tmux panes on socket `{}`: tmux unavailable",
                    display_safe(&socket, false)
                ));
            }
        }
        let pending: Vec<String> = workers
            .iter()
            .filter(|w| selected(w))
            .filter(|w| {
                if is_finished_status(&w.status) {
                    return false;
                }
                // A pane whose tail names a cause will not recover on its own.
                // Counting it as pending is what made `wait` block for the
                // whole timeout on a wedged harness.
                if matches!(&w.health, Health::Error(_)) {
                    return false;
                }
                let key = (tmux_for(w).socket, w.session.to_string());
                if needs_prime_roster(w) {
                    // A Prime session outlives its client pane. Follow the
                    // daemon row; a saved/archived session is not pending. If
                    // the roster failed, fall back to the pane instead of
                    // declaring the worker finished.
                    return match prime_snapshots.get(&*w.harness).and_then(|s| s.as_ref()) {
                        Some(snapshot) if snapshot.error.is_none() => snapshot.row_for(w).is_some(),
                        _ => alive.contains(&key),
                    };
                }
                alive.contains(&key)
            })
            .map(|w| w.name.to_string())
            .collect();
        let mut settled: Vec<Box<str>> = Vec::new();
        let now = std::time::Instant::now();
        // One membership set per tick: the filter used to rescan `pending` for
        // every worker, which is O(N^2) string compares on a wide wait.
        let pending_set: HashSet<&str> = pending.iter().map(|n| n.as_str()).collect();
        for w in workers
            .iter()
            .filter(|w| pending_set.contains(&*w.name))
        {
            let key = (tmux_for(w).socket, w.session.to_string());
            let handle = handles.get(&key.0).cloned().unwrap_or_else(|| tmux_for(w));
            if needs_prime_roster(w) {
                let Some(row) = prime_snapshots
                    .get(&*w.harness)
                    .and_then(|snapshot| snapshot.as_ref())
                    .and_then(|snapshot| snapshot.row_for(w))
                else {
                    continue;
                };
                let state = format!(
                    "{}:{}:{}",
                    row.activity, row.is_streaming, row.attached_clients
                );
                let idle = matches!(
                    crate::prime::status_for_row(row, alive.contains(&key)),
                    crate::prime::PrimeStatus::Waiting | crate::prime::PrimeStatus::Paused
                );
                match last_prime_state.get(&*w.name) {
                    Some((previous, since)) if *previous == state && idle => {
                        if idle_settle
                            && now.duration_since(*since)
                                >= Duration::from_secs(IDLE_SETTLE_SECS)
                        {
                            settled.push(w.name.clone());
                        }
                    }
                    _ => {
                        last_prime_state.insert(w.name.to_string(), (state, now));
                    }
                }
                continue;
            }
            // A scoped wait (`idle_settle` false) never settles on a quiet
            // pane, so the idle rule is pure cost there: skip it.
            if idle_settle {
                // The idle rule is a quiet period that begins when `wait`
                // begins, so a pane already quiet before the call is held for
                // the whole window instead of settling on the first tick. The
                // free activity stamp (`set_health` derives it from the
                // `#{window_activity}` column the status pass already reads,
                // so a quiet pane costs no fork) answers "how long has this
                // pane been quiet?" in whole seconds. Compare that age with
                // how long the wait has been running: an age at least as old
                // as the wait is quiet that began before the call, which only
                // the wait's own clock can end; a younger age is quiet that
                // began inside the window and settles on its own age.
                let watched = now.saturating_duration_since(started).as_secs();
                let stamp_settles = match w.last_output_secs {
                    Some(quiet) if quiet >= watched => watched >= IDLE_SETTLE_SECS,
                    Some(quiet) => quiet >= IDLE_SETTLE_SECS,
                    None => false,
                };
                if stamp_settles {
                    settled.push(w.name.clone());
                    continue;
                }
                // Fallback for a pane whose stamp is unusable - a backend that
                // reports no activity, or a TUI that keeps repainting, which
                // bumps the stamp without the answer changing: the text hash,
                // sampled every `IDLE_SAMPLE` instead of every tick. A failed
                // capture is unknown output, not a stable empty pane. The
                // first sample only starts the quiet window here.
                let due = match last_hash.get(&*w.name) {
                    Some((_, at)) => now.duration_since(*at) >= IDLE_SAMPLE,
                    None => true,
                };
                if !due {
                    continue;
                }
                let Some(hash) = handle
                    .capture(&w.session, 40)
                    .ok()
                    .map(|t| crate::util::fnv1a(&crate::util::sanitize_terminal_text(&t)))
                else {
                    continue;
                };
                // A sample that changes the text is output, so the quiet
                // window restarts from it, whichever rule is watching.
                match last_hash.get(&*w.name) {
                    Some((h, since)) if *h == hash => {
                        if now.duration_since(*since) >= Duration::from_secs(IDLE_SETTLE_SECS) {
                            settled.push(w.name.clone());
                        }
                        last_hash.insert(w.name.to_string(), (hash, *since));
                    }
                    _ => {
                        last_hash.insert(w.name.to_string(), (hash, now));
                    }
                }
            }
        }

        // One set per tick for the membership tests below, instead of a
        // rescan of `settled` per pending name.
        let settled_set: HashSet<&str> = settled.iter().map(|s| &**s).collect();
        let still_working: Vec<String> = pending
            .iter()
            .filter(|n| !settled_set.contains(n.as_str()))
            .cloned()
            .collect();
        // An unresolved name outranks an empty pending set: reporting
        // success while the requested worker still does not exist would
        // hide exactly the typo this check is for.
        let waiting_on_unknown = !unknown.is_empty() && now < deadline;
        if (still_working.is_empty() && !waiting_on_unknown) || now >= deadline {
            if !unknown.is_empty() {
                return Err(unknown_wait_error(&unknown));
            }
            // The idle rule only ends the wait early; it is not a completion
            // report. Never put a worker whose status is still running in
            // `finished`: a false join invites the caller to launch the next
            // wave over live workers. Idle workers stay in `pending`, with the
            // "(idle)" note in `statuses` explaining the early return.
            let finished: Vec<String> = workers
                .iter()
                .filter(|w| selected(w))
                .filter(|w| is_finished_status(&w.status))
                .map(|w| w.name.to_string())
                .collect();
            let finished_set: HashSet<&str> = finished.iter().map(|f| f.as_str()).collect();
            let reported_pending: Vec<String> = pending
                .iter()
                .filter(|name| !finished_set.contains(name.as_str()))
                .cloned()
                .collect();
            // An errored pane is reported with its reason and never as
            // finished: the harness is still running, and a false join is what
            // this clause exists to prevent.
            let errors: Vec<String> = workers
                .iter()
                .filter(|w| selected(w))
                .filter_map(|w| match &w.health {
                    Health::Error(reason) => Some(format!("{} ({})", w.name, reason)),
                    _ => None,
                })
                .collect();
            let summary: Vec<String> = workers
                .iter()
                .filter(|w| selected(w))
                .map(|w| {
                    let note = if settled_set.contains(&*w.name) {
                        " (idle)".to_string()
                    } else {
                        health_note(w)
                    };
                    format!("{}{}={}", w.name, note, w.status_label())
                })
                .collect();
            if scoped && workers.iter().all(|w| !selected(w)) {
                // A scope that matches nothing and will never match reads
                // like a clean join; say so instead.
                return Err(format!(
                    "no worker matches {}",
                    match (request.objective.trim().is_empty(), parent.as_ref()) {
                        (false, Some(parent)) => format!(
                            "objective `{}` and parent `{}`",
                            crate::objective::slug(&request.objective),
                            display_safe(parent, false)
                        ),
                        (false, None) =>
                            format!("objective `{}`", crate::objective::slug(&request.objective)),
                        (true, Some(parent)) => format!("parent `{}`", display_safe(parent, false)),
                        (true, None) => "the selector".to_string(),
                    }
                    .as_str()
                ));
            }
            return Ok(format!(
                "finished: {}. pending: {}. errors: {}. statuses: {}",
                if finished.is_empty() {
                    "none".to_string()
                } else {
                    finished.join(", ")
                },
                if reported_pending.is_empty() {
                    "none".to_string()
                } else {
                    reported_pending.join(", ")
                },
                if errors.is_empty() {
                    "none".to_string()
                } else {
                    errors.join(", ")
                },
                summary.join(", ")
            ));
        }
        // Hand the (refreshed) listing back for the next pass to recycle.
        prev = Some(crate::registry::Listing { pass, workers });
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// Type a task into a harness that has no prompt argument.
///
/// Keys sent before the TUI switches the terminal to raw mode are echoed to the
/// shell and lost, and there is no readiness signal to wait for. This waits for
/// the pane to paint, then for it to go quiet, and sends anyway after a bounded
/// grace period: a harness that animates its splash screen must not stall the
/// spawn forever.
///
/// The brief makes this the biggest paste mx sends. free-pi applies a bracketed
/// paste asynchronously and dropped the Enter that followed one, so the task
/// stayed parked in the composer; the wide gap and the confirming second Enter
/// (an empty composer ignores it) are what make the launch deliver itself.
fn deliver_task_by_keys(
    tmux: &Tmux,
    session: &str,
    text: &str,
    kind: crate::harness::HarnessKind,
) -> Result<Vec<String>, String> {
    use std::time::Duration;
    wait_for_pane_ready(tmux, session);
    // free-pi's `extended-keys` is set by `configure_session` at launch (it is
    // best-effort and only needs to be on before the TUI paints), so it is not
    // a separate fork here.
    // Newlines travel as one bracketed paste. That is the readable form, but a
    // harness that cannot finish a paste would never see the Enter.
    let payload = if kind.multiline_keys() {
        text.to_string()
    } else {
        collapse_to_one_line(text)
    };
    tmux.type_text(session, &payload)?;
    wait_for_pane_quiet(tmux, session, Duration::from_millis(2000));
    // free-pi drops the first Enter it receives after painting its TUI, and a
    // layout-based "did it send?" probe is unreliable on a screen that rotates
    // an ad and a credit counter. Press a measured number of times instead: the
    // editor discards a control character it cannot bind, and an empty composer
    // ignores Enter, so the presses after a successful submit change nothing.
    let presses = kind.submit_presses();
    for press in 0..presses {
        if press > 0 {
            std::thread::sleep(Duration::from_millis(1100));
        }
        tmux.press_enter(session)?;
    }
    // The blind burst covers the measured ~7 s window, but free-pi can keep
    // relaunching itself past it: the task then sits in the composer while mx
    // reports a successful spawn and `wait_workers` never resolves. Recover
    // the way an operator would - retype and submit once - but only when the
    // text is still visible on the input line.
    if kind == crate::harness::HarnessKind::Freepi && composer_holds(tmux, session, &payload) {
        let note = format!(
            "task still parked in `{}` after {} submit presses; retrying once",
            crate::util::display_safe(session, false),
            presses
        );
        std::thread::sleep(Duration::from_millis(1100));
        tmux.type_text(session, &payload)?;
        std::thread::sleep(Duration::from_millis(100));
        tmux.press_enter(session)?;
        // The note belongs in the spawn report (and its JSON), not only in the
        // project log: a caller parsing stdout must see the retry it paid for.
        return Ok(vec![note]);
    }
    Ok(Vec::new())
}

/// True when the tail of the task is still on the pane's input line. Only the
/// last non-empty line is checked: a wrapped long prompt keeps its last
/// characters at the cursor, while free-pi rotates an ad and a credit counter
/// elsewhere on the screen.
fn composer_holds(tmux: &dyn crate::backend::Backend, session: &str, payload: &str) -> bool {
    let tail = task_tail(payload);
    if tail.trim().is_empty() {
        return false;
    }
    let Ok(capture) = tmux.capture(session, 12) else {
        return false;
    };
    crate::util::sanitize_terminal_text(&capture)
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.contains(&tail))
}

/// Re-press Enter once when the message is still sitting on the pane's input
/// line, and record it: a send that only reached the composer must not be
/// reported as delivered. No retype — an extra Enter on an empty composer is
/// ignored by every harness, while a second copy of the text would be a real
/// duplicate if `composer_holds` guessed wrong from a transcript echo.
fn confirm_submitted(tmux: &dyn crate::backend::Backend, session: &str, payload: &str) {
    if !composer_holds(tmux, session, payload) {
        return;
    }
    let name = display_safe(session, false);
    if let Err(e) = tmux.press_enter(session) {
        crate::log::warning("send", &format!("{}: re-submit failed: {}", name, e));
        return;
    }
    crate::log::warning(
        "send",
        &format!(
            "message still parked in `{}` after the submit; pressed Enter again",
            name
        ),
    );
}

/// The last 32 characters of a prompt, in order. That fragment sits at the
/// cursor even when the rest of a long prompt wrapped across the pane.
fn task_tail(payload: &str) -> String {
    payload
        .chars()
        .rev()
        .take(32)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

/// Fold a multiline prompt into one line for a harness that must not see a
/// bracketed paste. Paragraph and line breaks become single spaces.
fn collapse_to_one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for word in text.split_whitespace() {
        if pending_space {
            out.push(' ');
        }
        out.push_str(word);
        pending_space = true;
    }
    out
}

/// Wait until the pane stops changing, so the paste is fully applied before the
/// Enter is sent. Bounded: a harness that animates forever must not hold the
/// spawn.
fn wait_for_pane_quiet(tmux: &dyn crate::backend::Backend, session: &str, cap: std::time::Duration) {
    let started = std::time::Instant::now();
    let mut previous = String::new();
    while started.elapsed() < cap {
        std::thread::sleep(std::time::Duration::from_millis(150));
        let pane = tmux.capture(session, 60).unwrap_or_default();
        if !pane.is_empty() && pane == previous {
            return;
        }
        previous = pane;
    }
}

fn wait_for_pane_ready(tmux: &dyn crate::backend::Backend, session: &str) {
    use std::time::{Duration, Instant};
    let started = Instant::now();
    let mut first_paint: Option<Instant> = None;
    let mut previous = String::new();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let pane = tmux.capture(session, 60).unwrap_or_default();
        if !pane.trim().is_empty() && first_paint.is_none() {
            first_paint = Some(Instant::now());
        }
        if let Some(paint) = first_paint {
            let quiet = pane == previous;
            if (quiet && paint.elapsed() >= Duration::from_millis(900))
                || paint.elapsed() >= Duration::from_millis(3500)
            {
                return;
            }
        }
        if started.elapsed() >= Duration::from_secs(15) {
            // A harness that draws nothing must not block the spawn: the task
            // is typed anyway, and `mx worker capture` shows what happened.
            return;
        }
        previous = pane;
    }
}

pub fn set_status(root: &Path, name: &str, status: &str) -> Result<Worker, String> {
    const ALLOWED: &[&str] = &["running", "waiting", "done", "error", "paused", "killed"];
    if !ALLOWED.contains(&status) {
        return Err(format!(
            "invalid status `{}` (use {})",
            display_safe(status, false),
            ALLOWED.join(", ")
        ));
    }
    // `killed` is not a label: it is the record of a closed tmux session. A
    // status write that only renamed the worker left a live harness that the
    // dashboard still showed as a session.
    if status == "killed" {
        return Err(
            "status `killed` is set by `mx worker kill NAME`; a status write cannot close the session"
                .to_string(),
        );
    }
    let outcome = (|| -> Result<Worker, String> {
        let _lock = crate::registry::lock(root)?;
        let mut agent = crate::registry::find(root, name)?
            .ok_or_else(|| format!("agent `{}` does not exist", display_safe(name, false)))?;
        agent.status = status.into();
        agent.updated = crate::util::now_secs();
        crate::registry::save(root, &agent)?;
        Ok(agent)
    })();
    match outcome {
        Ok(agent) => {
            // A channel left over from an earlier self-report would
            // otherwise be merged back on the next refresh: apply_status_channels
            // rewrites the record whenever the channel's status differs, and it
            // carries the old timestamp. The record just written wins.
            let _ = std::fs::remove_file(crate::registry::status_channel(root, name));
            Ok(agent)
        }
        Err(first) => {
            // When `.mx` is read-only to the worker, even the registry lock
            // cannot be taken. Leave the self-report in this worker's channel;
            // the host merges it on the next refresh. Only the caller's own
            // status can be reported this way: no other channel file is
            // writable.
            crate::registry::write_status_channel(root, name, status).map_err(|e| {
                format!("{} (the shared record could not be updated: {})", e, first)
            })?;
            let mut agent = crate::registry::find(root, name)?.ok_or(first)?;
            agent.status = status.into();
            agent.updated = crate::util::now_secs();
            Ok(agent)
        }
    }
}

/// Send a prompt to a worker and mark it running, as one locked sequence.
///
/// Both the CLI `send` and the MCP message tools call this: doing
/// `find` + `send_text` + `save` by hand could resurrect a record that a
/// concurrent kill removed in between. `from` names the sender (empty for an
/// unattributed caller) so the message log tells children apart.
///
/// The sequence is locked at both ends and open in the middle: find and
/// gate under the lock, `send_text` outside it, then re-find and save
/// under a fresh lock. The open middle is what lets a broadcast run its
/// sends concurrently — `send_text` waits out a measured 100 ms Enter
/// gap, and holding the project lock across it would serialise a whole
/// fan-out. The re-find is the kill guard: a record killed while the text
/// was typing is gone when we come back, and the send reports `not
/// running` instead of saving a resurrection.
///
/// A settled worker stays settled: delivering a message to a done/error/
/// paused/killed worker does not flip it back to running, so a broadcast to
/// a finished team does not un-finish it and hang every wait.
pub fn send_as(root: &Path, name: &str, from: &str, text: &str) -> Result<Worker, String> {
    if text.trim().is_empty() {
        return Err("message cannot be empty".to_string());
    }
    // When the state directory is read-only to the caller, the lock cannot be
    // taken. That is the shape of a worker messaging its parent: fall back
    // to a lock-free send that leaves the record alone and queues the log
    // line in the worker's maildrop (see `messages::append`).
    let locate = || -> Result<(Tmux, Box<str>, Worker), String> {
        let agent = crate::registry::find(root, name)?.ok_or_else(|| unknown_worker_error(name))?;
        // Delivery to a settled worker is legal - it must not revive it - so the
        // gate is pane liveness, not the record's status: a `done` worker whose
        // session is still up must still receive the text.
        let target = tmux_for(&agent);
        if !target.session_live(&agent.session) {
            return Err(format!(
                "worker `{}` is not running",
                display_safe(&agent.name, false)
            ));
        }
        Ok((target, agent.session.clone(), agent))
    };
    // The lock is a host-side write; a read-only caller cannot take it.
    // Either branch locates the worker, but only the locked one may save.
    let (gate, lock_free) = match crate::registry::lock(root) {
        Ok(_guard) => (locate()?, false),
        Err(_) => (locate()?, true),
    };
    // No lock held here: the 100 ms gap and the tmux forks of a fan-out
    // all overlap in this window.
    gate.0.send_text(&gate.1, text)?;
    // tmux accepting the bytes is not the harness having submitted them: the
    // spawn path already re-checks its composer because a TUI that repaints
    // can swallow the Enter and leave the prompt parked while mx reports
    // success. The message path had no such check, so a send that landed in
    // the composer looked delivered in `message_worker`, in the message log
    // and in the sender's own transcript. One extra Enter is a no-op on an
    // empty composer, which is why the recovery is a re-press and not a
    // retype: retyping would duplicate the message when the guess is wrong.
    confirm_submitted(&gate.0, &gate.1, text);
    if lock_free {
        if let Err(e) = crate::messages::append(root, name, from, text) {
            eprintln!("warning: {e}");
        }
        return Ok(gate.2);
    }
    let _lock = crate::registry::lock(root)?;
    let mut agent = crate::registry::find(root, name)?.ok_or_else(|| {
        // Killed while the text was typing. The text may be sitting in a
        // dead pane, but the record is gone: fail rather than resurrect.
        format!("worker `{}` is not running", display_safe(name, false))
    })?;
    if agent.session != gate.1 {
        // Some other worker now owns the name; our text landed elsewhere
        // and this record is not ours to touch.
        return Err(format!(
            "worker `{}` is not running",
            display_safe(name, false)
        ));
    }
    // A message to a settled worker is not a revival: done/error/paused/killed
    // are terminal, and marking one running on delivery made a broadcast to a
    // finished team un-finish every member and hang every wait. The worker may
    // do the work; it is still the one that reports the new status.
    if !is_terminal_status(&agent.status) {
        agent.status = "running".into();
    }
    agent.updated = crate::util::now_secs();
    crate::registry::save(root, &agent)?;
    // Only a landed send is logged, and the log line lands in the same
    // locked window as the save, so a kill cannot split them.
    if let Err(e) = crate::messages::append(root, name, from, text) {
        // The delivery happened; the log is a convenience and must not
        // fail it after the fact.
        eprintln!("warning: {e}");
    }
    Ok(agent)
}

/// The orchestrator for a spawn that has already listed the registry.
pub fn orchestrator_session_among(cfg: &Config, tmux: &dyn crate::backend::Backend, known: &[Worker]) -> String {
    if !cfg.general.orchestrator_session.trim().is_empty() {
        return cfg.general.orchestrator_session.trim().to_string();
    }
    orchestrator_from_env_or_tmux(cfg, tmux, known)
}

pub fn orchestrator_session_for_tui(tmux: &dyn crate::backend::Backend, root: &Path) -> String {
    let cfg = Config::load(root).unwrap_or_default();
    let listed = crate::registry::list(root).unwrap_or_default();
    orchestrator_session_among(&cfg, tmux, &listed)
}

/// The fallbacks both a spawn and the dashboard share.
fn orchestrator_from_env_or_tmux(cfg: &Config, tmux: &dyn crate::backend::Backend, known: &[Worker]) -> String {
    // An agent's env carries the orchestrator it was started from. It is more
    // reliable than the current tmux client session, which is whatever the
    // user happens to be looking at (often the dashboard).
    if let Ok(v) = env::var("MX_ORCHESTRATOR") {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    // `display-message -p '#S'` without an attached client returns the most
    // recently created session: the first worker, from the second spawn on.
    // Recording that as the orchestrator made every later worker a child of
    // its sibling, so only a session mx does not manage may answer here.
    if crate::tmux::inside_tmux() {
        let current = tmux.current_session().unwrap_or_default();
        if !current.is_empty() && !known.iter().any(|a| a.session.as_ref() == current) {
            return current;
        }
    }
    // Outside tmux, `display-message` has no client. With a single session,
    // that session is the obvious home; with several, ask the config instead
    // of guessing.
    unmanaged_session(cfg, tmux, known)
}

fn unmanaged_session(cfg: &Config, tmux: &dyn crate::backend::Backend, known: &[Worker]) -> String {
    let prefix = &cfg.general.session_prefix;
    let mut candidates: Vec<String> = tmux
        .sessions()
        .into_iter()
        .filter(|name| {
            !name.starts_with(prefix) && !known.iter().any(|k| k.session.as_ref() == name)
        })
        .collect();
    if candidates.len() == 1 {
        candidates.remove(0)
    } else {
        String::new()
    }
}
