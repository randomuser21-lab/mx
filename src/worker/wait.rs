use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;
use std::time::Duration;
use super::*;

/// Who `wait` is watching, and how it decides a watcher is done.
///
/// `names` is an explicit list; `objective` and `parent` are selectors that
/// resolve against the live registry, so a worker spawned by someone else
/// while we wait joins the watch instead of being missed. `idle_settle` keeps
/// the output-stability heuristic: a harness that answered keeps its pane
/// alive, so its status never clears on its own and stable terminal output is
/// treated as finished after a short delay. The default is `idle_settle = true`;
/// the callers that pass an explicit scope (names, objective or parent) turn it
/// off, because a false join there reports live workers as done. Even with the
/// rule on, an idle worker is only an early end to the wait: it stays in
/// `pending`, never in `finished`, while its status is still running.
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
    let mut prime_snapshots: HashMap<String, Option<std::sync::Arc<crate::prime::Snapshot>>> =
        HashMap::new();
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
                    scope_label(objective.as_deref(), parent.as_deref())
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
