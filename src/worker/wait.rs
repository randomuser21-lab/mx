use super::{
    health_note, is_finished_status, is_wedged, refresh_statuses_checking, refresh_statuses_once,
    scope_label, tmux_for, unknown_wait_error, Health, PaneCheck, IDLE_SAMPLE, IDLE_SETTLE_SECS,
    UNKNOWN_NAME_GRACE,
};
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;
use std::time::Duration;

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
pub(crate) struct WaitRequest {
    pub names: Option<Vec<String>>,
    pub objective: String,
    pub parent: Option<String>,
    pub idle_settle: bool,
    /// Leave out the workers that are already finished when the wait starts,
    /// so waiting for the rest of a scope does not return on the ones the
    /// caller has already read.
    pub pending_only: bool,
    pub timeout_secs: u64,
}

impl Default for WaitRequest {
    fn default() -> WaitRequest {
        WaitRequest {
            names: None,
            objective: String::new(),
            parent: None,
            idle_settle: true,
            pending_only: false,
            timeout_secs: 45,
        }
    }
}

/// The structured result of a wait that produced a report. The
/// completion verdict is decided here, once, instead of each caller
/// re-deriving it from the report text (`mx worker wait` used to parse
/// `pending:` out of the string and compare elapsed time with the
/// timeout).
///
/// `timed_out` is set only when the deadline was reached with work
/// still unfinished *and unsettled*: a worker the idle rule settled,
/// or a wedged pane reported under `errors:`, ends the wait early
/// under the caller's own rule and stays a success even if that
/// happens on the deadline tick, while a `pending` (approval)
/// worker never settles and so counts as timed out at the deadline.
///
/// `disappeared` names selected workers that are gone when the
/// wait ends — vanished from the registry while it was running
/// (`kill --forget`, prune) — or that are present under a different
/// incarnation than the one first seen (a same-name respawn: the
/// session+created+token incarnation key differs). A brief absence that
/// resolves to the same incarnation is not a disappearance:
/// approve and restore remove and rewrite the record under the
/// same token (a restart mints a new one), so an absence is given
/// the unknown-name
/// grace to reappear before it can end the wait. A worker that was
/// never seen is not listed here: a requested name that never
/// appears stays the `unknown worker` error and a scope that never
/// matched stays the `no worker matches` error, both returned as
/// `Err` exactly as before.
/// `disappeared` is the one bucket beside `report` that the CLI verdict
/// reads: a worker that vanished (or was respawned under a new incarnation)
/// while the wait ran makes the wait a non-success even though a report was
/// still produced. Everything else the caller sees is the report text.
#[derive(Debug, Clone)]
pub(crate) struct WaitOutcome {
    pub report: String,
    pub timed_out: bool,
    pub disappeared: Vec<String>,
}

/// Wait until a selected worker is finished, for `mx worker wait`.
///
/// The wait returns as soon as one selected worker has a finished status
/// (`done`, `error` or `killed`), or when every selected worker has settled
/// (idle-settled, errored or finished), or at the deadline. The report still
/// lists the finished workers and the ones that are pending.
pub(crate) fn wait(root: &Path, request: &WaitRequest) -> Result<WaitOutcome, String> {
    use std::collections::{HashMap, HashSet};
    let timeout = request.timeout_secs.clamp(1, 120);
    // An empty list means "all workers".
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
    // LC-05: load the config once so each refresh tick can sweep expired
    // approvals (a pending worker whose deadline passes is denied during
    // the wait instead of waiting forever) - `cfg = None` skipped the
    // sweep entirely. A config that fails to load falls back to the old
    // no-sweep pass; the pending-aware accounting below still reports
    // approval-pending workers truthfully in that case.
    let cfg = crate::config::Config::load(root).ok();
    // Borrowed, not moved: the same fields are read again in the final
    // report and in the no-match error, and cloning them per iteration to
    // satisfy the closure would be waste.
    let in_scope = |w: &Worker| {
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
            .is_none_or(|n| n.iter().any(|name| name.as_str() == &*w.name))
    };
    // `--pending`: finished before the wait began, by incarnation, so a
    // respawn under the same name is watched again.
    let mut already_finished: Vec<Worker> = Vec::new();
    if request.pending_only {
        let mut workers = crate::registry::list(root)?;
        refresh_statuses_once(root, cfg.as_ref(), &mut workers, true);
        let all_known = names
            .iter()
            .flatten()
            .all(|name| workers.iter().any(|w| &*w.name == name));
        workers.retain(|w| in_scope(w));
        let watched = workers.len();
        workers.retain(|w| is_finished_status(&w.status));
        if all_known && watched > 0 && workers.len() == watched {
            return Ok(WaitOutcome {
                report: format!(
                    "nothing left to wait for: every selected worker is already finished: {}",
                    status_list(&workers)
                ),
                timed_out: false,
                disappeared: Vec::new(),
            });
        }
        already_finished = workers;
    }
    let selected = |w: &Worker| {
        in_scope(w)
            && !already_finished
                .iter()
                .any(|done| done.name == w.name && done.same_incarnation(w))
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
    let mut last_hash: HashMap<String, (u64, std::time::Instant)> = HashMap::new();
    // Most ticks find nothing new, and each one is a full registry pass plus a
    // `tmux list-panes` fork. The delay grows while the answer stands still and
    // snaps back to the fast figure the moment it moves.
    let mut last_digest = 0u64;
    let mut idle_ticks: u32 = 0;
    // Waiting on a name that does not exist is a caller mistake, not a
    // reason to report a quiet success after the whole timeout.
    let known = crate::registry::list_snapshot(root, None)?;
    // Requested names are validated against each fresh listing inside the
    // loop rather than against this snapshot: a worker spawned by someone
    // else while we wait is legitimate, and only a typo should fail. The
    // grace period keeps a real typo from burning the whole timeout, and an
    // unknown name still fails at the deadline if it never appears.
    let mut unknown: Vec<String> = Vec::new();
    if let Some(requested) = &names {
        for name in requested {
            if !known.workers.iter().any(|w| &*w.name == name) {
                unknown.push(name.clone());
            }
        }
    }
    // The first incarnation seen per selected name, name ->
    // `incarnation_key()` (session + created + token), seeded from the same
    // pre-loop listing.
    // Compared against the incarnation present when the wait ends,
    // a different tuple is a same-name respawn. `missing_since`
    // clocks how long a seen name has been absent (see the per-tick
    // fold below).
    let mut first_seen: HashMap<String, (Box<str>, u64, Box<str>)> = known
        .workers
        .iter()
        .filter(|w| selected(w))
        .map(|w| (w.name.to_string(), w.incarnation_key()))
        .collect();
    let mut missing_since: HashMap<String, std::time::Instant> = HashMap::new();
    let started = std::time::Instant::now();
    // The listing the previous pass produced. Handing it back lets the next
    // pass move unchanged records across instead of re-reading and re-parsing
    // every file; a record touched since is read again.
    let mut prev = Some(known);
    loop {
        let crate::registry::Listing {
            pass, mut workers, ..
        } = crate::registry::list_snapshot(root, prev.take())?;
        // Keep the final summary and the pending set on the same statuses the
        // dashboard and `list` show; a dead pane must not read "running". The
        // pane snapshot comes back too, so the liveness pass below does not
        // fork a second `list-panes -a` per socket.
        // Only the selected workers' panes are read.
        let check = |w: &Worker| {
            if selected(w) {
                PaneCheck::Turns
            } else {
                PaneCheck::Skip
            }
        };
        let (_, panes) = refresh_statuses_checking(root, cfg.as_ref(), &mut workers, true, &check);
        // Fold this tick into the disappearance tracking. Present
        // names record their first incarnation (a respawned
        // replacement keeps the original in `first_seen`, so it
        // still reads as disappeared at the end even if the new
        // incarnation finishes). Absent names start a grace clock:
        // approve/restore remove and rewrite a record under the same
        // incarnation (token preserved), so a name that reappears
        // inside the grace clears its clock and is not a
        // disappearance -- a restart mints a new token, so its name
        // reappears but the first incarnation still reads as gone at
        // the end -- while one still absent when its grace runs
        // out (or at the deadline) is reported as disappeared in
        // the final branch below.
        {
            let current: HashMap<String, (Box<str>, u64, Box<str>)> = workers
                .iter()
                .filter(|w| selected(w))
                .map(|w| (w.name.to_string(), w.incarnation_key()))
                .collect();
            for (name, incarnation) in &current {
                first_seen
                    .entry(name.clone())
                    .or_insert_with(|| incarnation.clone());
            }
            missing_since.retain(|name, _| !current.contains_key(name));
            for name in first_seen.keys() {
                if !current.contains_key(name) {
                    missing_since
                        .entry(name.clone())
                        .or_insert_with(std::time::Instant::now);
                }
            }
        }
        // Everything this loop's next decision depends on, fingerprinted: two
        // ticks with the same digest cannot change the answer, so the sleep
        // between them may grow. Taken here, before any of the early returns,
        // so a tick that ends the wait never pays for it.
        let digest = wait_digest(&workers, &selected);
        if digest == last_digest {
            idle_ticks = idle_ticks.saturating_add(1);
        } else {
            last_digest = digest;
            idle_ticks = 0;
        }
        if !unknown.is_empty() {
            unknown.retain(|name| !workers.iter().any(|w| &*w.name == name));
            if !unknown.is_empty() && started.elapsed() >= UNKNOWN_NAME_GRACE {
                return Err(unknown_wait_error(&unknown));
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
            for ((session, _pane_id), pane) in by_session {
                if pane.alive {
                    alive.insert((socket.clone(), session.clone()));
                }
            }
        }
        // The set above is keyed by session, not by pane id: a worker's
        // record does not carry a pane id, so "some live pane on this
        // session" is the liveness the wait rules judge — the id keying
        // inside the snapshot only stops two incarnations of one session
        // from aliasing into a single stale entry.
        // A socket the status pass could not reach is a transport failure, not
        // an empty world: `refresh_statuses_checking` leaves an unreachable socket
        // out of `panes`, so a selected worker on it must fail the wait rather
        // than read as finished. Workers whose classification needs no pane
        // are exempt (LC-05): a `pending` worker has no session yet - its
        // socket may have no tmux server at all - and a finished
        // (record-terminal) worker is finished by its record, not by a
        // pane snapshot. A still-running worker on a dead socket keeps
        // failing the wait exactly as before.
        for w in workers.iter().filter(|w| selected(w)) {
            if &*w.status == "pending" || is_finished_status(&w.status) {
                continue;
            }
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
                // LC-05: a pending worker has no session yet, so the
                // pane-alive test below excluded it - `wait` then reported
                // "finished: none. pending: none" for a worker still
                // awaiting approval. It is pending work until
                // approve/deny/sweep moves it, never finished.
                if &*w.status == "pending" {
                    return true;
                }
                // A pane whose tail names a cause will not recover on its own.
                // Counting it as pending is what made `wait` block for the
                // whole timeout on a wedged harness.
                if is_wedged(w) {
                    return false;
                }
                let key = (tmux_for(w).socket, w.session.to_string());
                alive.contains(&key)
            })
            .map(|w| w.name.to_string())
            .collect();
        // A finished worker ends the wait on its own: the caller reads its
        // result and plans the next step while the rest of the scope keeps
        // running. An unresolved name, a missing-worker grace or the deadline
        // still decides first (below).
        let any_finished = workers
            .iter()
            .filter(|w| selected(w))
            .any(|w| is_finished_status(&w.status));
        let mut settled: Vec<Box<str>> = Vec::new();
        let now = std::time::Instant::now();
        // One membership set per tick: the filter used to rescan `pending` for
        // every worker, which is O(N^2) string compares on a wide wait.
        let pending_set: HashSet<&str> = pending.iter().map(std::string::String::as_str).collect();
        for w in workers.iter().filter(|w| pending_set.contains(&*w.name)) {
            // A pending worker has no pane to settle: it awaits a human
            // decision, not a quiet period. Skipping it here keeps the
            // idle rule from ending the wait over an undecided request.
            if &*w.status == "pending" {
                continue;
            }
            let key = (tmux_for(w).socket, w.session.to_string());
            let handle = handles.get(&key.0).cloned().unwrap_or_else(|| tmux_for(w));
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
                if stamp_settles(w.last_output_secs, watched) {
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
        let still_working = !pending.iter().all(|n| settled_set.contains(n.as_str()));
        // An unresolved name outranks an empty pending set: reporting
        // success while the requested worker still does not exist would
        // hide exactly the typo this check is for.
        let waiting_on_unknown = !unknown.is_empty() && now < deadline;
        // An absence still inside its grace cannot end the wait on
        // its own: the worker may be mid-relaunch (approve and
        // restore rewrite the record under the same incarnation).
        // The deadline still ends it, grace or not.
        let missing_in_grace = missing_since
            .values()
            .any(|since| since.elapsed() < UNKNOWN_NAME_GRACE);
        if ((any_finished || !still_working) && !waiting_on_unknown && !missing_in_grace)
            || now >= deadline
        {
            if !unknown.is_empty() {
                return Err(unknown_wait_error(&unknown));
            }
            // Who disappeared, judged at the end: a seen name that
            // is absent now, or present under a different
            // incarnation than the one first seen. Sorted so the
            // report does not depend on map iteration order.
            let disappeared: Vec<String> = {
                let current: HashMap<String, (Box<str>, u64, Box<str>)> = workers
                    .iter()
                    .filter(|w| selected(w))
                    .map(|w| (w.name.to_string(), w.incarnation_key()))
                    .collect();
                let mut gone: Vec<String> = first_seen
                    .iter()
                    .filter(|(name, first)| {
                        current.get(name.as_str()).is_none_or(|now| now != *first)
                    })
                    .map(|(name, _)| name.clone())
                    .collect();
                gone.sort();
                gone
            };
            // A timeout is the deadline reached with unsettled work
            // still pending. `still_working` already excludes the
            // two early-success shapes — idle-settled workers are
            // in `settled`, wedged panes are not in `pending` at
            // all — so either stays a success even on the deadline
            // tick, while `pending_approval` workers (never settled)
            // and plain running workers time out here.
            let timed_out = now >= deadline && still_working && !any_finished;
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
            let finished_set: HashSet<&str> =
                finished.iter().map(std::string::String::as_str).collect();
            let reported_pending: Vec<String> = pending
                .iter()
                .filter(|name| !finished_set.contains(name.as_str()))
                .cloned()
                .collect();
            // LC-05 dedicated section: workers still awaiting an approval
            // decision (or its deadline). They appear in `pending` above
            // too - they are unfinished work - but this section says *why*.
            let pending_approval: Vec<String> = workers
                .iter()
                .filter(|w| selected(w))
                .filter(|w| &*w.status == "pending")
                .map(|w| w.name.to_string())
                .collect();
            // An errored pane is reported with its reason and never as
            // finished: the harness is still running, and a false join is what
            // this clause exists to prevent.
            let mut error_entries: Vec<String> = Vec::new();
            for w in workers.iter().filter(|w| selected(w)) {
                if let Health::Error(reason) = &w.health {
                    error_entries.push(format!("{} ({})", w.name, reason));
                }
            }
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
            // A scope that matches nothing and will never match reads
            // like a clean join; say so instead. A scope whose worker
            // matched and then disappeared is not that scope: it
            // produced a report (below, returned as a non-success
            // outcome) rather than this error.
            if scoped && disappeared.is_empty() && workers.iter().all(|w| !selected(w)) {
                return Err(format!(
                    "no worker matches {}",
                    scope_label(objective.as_deref(), parent.as_deref())
                ));
            }
            // `pending_approval` sits after `errors` so the long-standing
            // "finished: ... pending: ... errors: ..." prefix stays intact.
            // `disappeared` is appended only when non-empty, so a
            // successful report keeps its exact previous shape.
            let mut report = format!(
                "finished: {}. pending: {}. errors: {}. pending_approval: {}. statuses: {}",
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
                if error_entries.is_empty() {
                    "none".to_string()
                } else {
                    error_entries.join(", ")
                },
                if pending_approval.is_empty() {
                    "none".to_string()
                } else {
                    pending_approval.join(", ")
                },
                if summary.is_empty() {
                    "none".to_string()
                } else {
                    summary.join(", ")
                }
            );
            if !disappeared.is_empty() {
                report.push_str(". disappeared: ");
                report.push_str(&disappeared.join(", "));
            }
            if !already_finished.is_empty() {
                report.push_str(". already finished: ");
                report.push_str(&status_list(&already_finished));
            }
            return Ok(WaitOutcome {
                report,
                timed_out,
                disappeared,
            });
        }
        // Hand the (refreshed) listing back for the next pass to recycle.
        prev = Some(crate::registry::Listing {
            pass,
            steady: false,
            workers,
        });
        // 400 ms while the answer is moving, then 1 s and 2 s once it stands
        // still: a tick that changes nothing costs a registry pass and a tmux
        // fork, and a settled wait is exactly when that buys nothing.
        std::thread::sleep(std::time::Duration::from_millis(match idle_ticks {
            0..=1 => 400,
            2..=4 => 1000,
            _ => 2000,
        }));
    }
}

/// `name=status` for each worker, as in the report's `statuses:` clause.
fn status_list(workers: &[Worker]) -> String {
    workers
        .iter()
        .map(|w| format!("{}={}", w.name, w.status_label()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A cheap fingerprint of everything the wait loop's next decision depends on:
/// each selected worker's name, status word, health word, idle flag and last
/// update. Identical digests mean the loop would do the same thing again, which
/// is what lets the delay between ticks grow. Nothing is allocated: the fields
/// are the `&str`/`u64` the refresh pass just produced.
fn wait_digest(
    workers: &[crate::registry::Worker],
    selected: &dyn Fn(&crate::registry::Worker) -> bool,
) -> u64 {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mix = |hash: &mut u64, bytes: &[u8]| {
        for &byte in bytes {
            *hash = (*hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
        }
    };
    for worker in workers.iter().filter(|w| selected(w)) {
        mix(&mut hash, worker.name.as_bytes());
        mix(&mut hash, worker.status_label().as_bytes());
        mix(&mut hash, worker.health.as_str().as_bytes());
        mix(&mut hash, &worker.updated.to_le_bytes());
        mix(&mut hash, &[u8::from(worker.idle)]);
    }
    hash
}

/// Whether a pane's activity stamp says its quiet period is over.
///
/// The rule is one sentence: a pane has settled once it has been quiet for
/// [`IDLE_SETTLE_SECS`], measured either from the wait's own clock (quiet that
/// began *before* the call, which only the wait can end) or from the pane's own
/// age (quiet that began inside the window, which settles on its own).
///
/// It is a function so the boundary is testable without a clock: `watched` is
/// how long the wait has been running, in whole seconds, and a test can pass
/// any pair. The two arms used to be written out at the call site, where the
/// only way to exercise them was to sleep through a real quiet period.
fn stamp_settles(last_output_secs: Option<u64>, watched: u64) -> bool {
    match last_output_secs {
        // Quiet began before the wait started: hold it for the whole window,
        // so an already-quiet pane cannot settle on the first tick.
        Some(quiet) if quiet >= watched => watched >= IDLE_SETTLE_SECS,
        // Quiet began inside the window: it settles on its own age.
        Some(quiet) => quiet >= IDLE_SETTLE_SECS,
        // No activity stamp at all: the text-hash fallback decides.
        None => false,
    }
}

#[cfg(test)]
mod settle_tests {
    use super::{stamp_settles, IDLE_SETTLE_SECS};

    #[test]
    fn a_pane_quiet_before_the_wait_is_held_for_the_whole_window() {
        // Quiet for an hour already, wait just started: not settled, then
        // settled exactly at the window boundary.
        assert!(!stamp_settles(Some(3600), 0));
        assert!(!stamp_settles(Some(3600), IDLE_SETTLE_SECS - 1));
        assert!(stamp_settles(Some(3600), IDLE_SETTLE_SECS));
    }

    #[test]
    fn a_pane_that_went_quiet_inside_the_window_settles_on_its_own_age() {
        // The wait is older than the quiet period, so the pane's own age is the
        // one that counts.
        assert!(!stamp_settles(
            Some(IDLE_SETTLE_SECS - 1),
            IDLE_SETTLE_SECS + 10
        ));
        assert!(stamp_settles(Some(IDLE_SETTLE_SECS), IDLE_SETTLE_SECS + 10));
    }

    #[test]
    fn no_activity_stamp_never_settles_here() {
        // A backend that reports no activity leaves the decision to the text
        // hash, never to this rule.
        assert!(!stamp_settles(None, 0));
        assert!(!stamp_settles(None, 10 * IDLE_SETTLE_SECS));
    }
}
