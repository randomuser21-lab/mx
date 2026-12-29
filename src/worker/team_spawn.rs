use super::{
    check_name, depth_in, is_finished_status, plan_stream, ready_to_start, refresh_statuses,
    resolve_working_dir, session_name, session_slug, spawn, SpawnRequest, StreamBudget, StreamPlan,
    TeamSpawned, MAX_TEAM,
};
use crate::config::Config;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;
use std::time::Duration;

/// Poll the registry until at least one of `names` reaches a finished status
/// (or its pane is gone), or `timeout` elapses. Returns the names that settled
/// and whether the timeout was hit.
///
/// The stream needs "did anything free up", not the full `wait` report: it
/// returns as soon as the first member settles so the next one can take that
/// slot, and it must not call a quiet pane finished. A finished status or a
/// dead pane is the only thing that frees memory, so it is the only thing
/// that settles a member here.
pub(crate) fn settle_any(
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
        let Ok(crate::registry::Listing {
            pass, mut workers, ..
        }) = crate::registry::list_snapshot(root, prev.take())
        else {
            // A registry that cannot be read is not an empty one: retrying is
            // the only honest answer, and the deadline still bounds it.
            if std::time::Instant::now() >= deadline {
                return (settled, true);
            }
            std::thread::sleep(Duration::from_millis(250));
            continue;
        };
        // The wait deadline is the contract here; a refresh warning is
        // logged where the project log can find it, never swallowed.
        let warning = refresh_statuses(root, Some(cfg), &mut workers, true);
        if let Some(warning) = warning {
            crate::log::warning("team settle", &warning);
        }
        live.retain(|name| {
            let Some(worker) = workers.iter().find(|w| &*w.name == name.as_str()) else {
                // A record that vanished is settled: it no longer holds a
                // slot, and dropping it from `live` without reporting it
                // would leave the caller's `running` spinning on a name that
                // can never settle again.
                settled.push(name.clone());
                return false;
            };
            if is_finished_status(&worker.status) {
                settled.push(name.clone());
                return false;
            }
            true
        });
        // Return as soon as one member settles: the caller fills that slot
        // with the next member instead of waiting for the whole running set.
        if !settled.is_empty() {
            return (settled, false);
        }
        if live.is_empty() {
            return (settled, false);
        }
        if std::time::Instant::now() >= deadline {
            return (settled, true);
        }
        prev = Some(crate::registry::Listing {
            pass,
            steady: false,
            workers,
        });
        std::thread::sleep(Duration::from_millis(250));
    }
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
pub(crate) fn spawn_team(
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
            "a team is at most {MAX_TEAM} workers; split it or spawn the rest with `mx worker spawn`"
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
                cfg.enabled_harnesses()
                    .map(|h| display_safe(&h.name, false))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    let dir = resolve_working_dir(requests[0].dir.as_deref().unwrap_or(root))?;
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
                    .map_or(0, |p| p + 1),
                i + 1,
                session
            ));
        }
    }
    for (i, request) in requests.iter().enumerate() {
        let name = request.name.trim();
        if existing.iter().any(|a| &*a.name == name) {
            return Err(format!("worker `{name}` already exists"));
        }
        let tmux_session = &sessions[i];
        if tmux.has_session(tmux_session) {
            return Err(format!(
                "tmux session `{}` already exists but is not tracked; close it or choose another name",
                display_safe(tmux_session, false)
            ));
        }
    }
    // Each member is checked against its OWN parent: a direct caller of the
    // pub `spawn_team` may pass heterogeneous parents, and the pre-flight must
    // match what each member's spawn will enforce.
    for request in &requests {
        let parent = request.parent.clone().unwrap_or_default();
        let depth = if parent.is_empty() {
            0
        } else {
            depth_in(&existing, &parent) + 1
        };
        if depth > cfg.general.max_depth {
            return Err(format!(
                "worker `{}`: nesting limit reached (max_depth = {}); ask the orchestrator to spawn this team",
                display_safe(request.name.trim(), false),
                cfg.general.max_depth
            ));
        }
    }
    drop(lock);
    let mut launch = TeamSpawned::default();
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
        // Start the batch concurrently: one slow `tmux new-session` no longer
        // delays every other member. Each thread re-lists under its own
        // registry lock, so two concurrent spawns cannot both claim a name.
        let batch: Vec<(usize, SpawnRequest)> = requests.into_iter().enumerate().collect();
        for (_, name, result) in spawn_batch(root, cfg, tmux, batch) {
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
    Ok(launch)
}

/// How long a stream waits for members to settle before it stops and reports
/// the rest as deferred. A batch run can take an hour, so the default is
/// generous; `--stream-timeout` is the caller's own bound.
pub(crate) const DEFAULT_SETTLE_SECS: u64 = 3600;
/// Upper bound on one settle wait, so a typo cannot wedge a caller for a day.
pub(crate) const MAX_SETTLE_SECS: u64 = 86_400;

pub(crate) fn settle_timeout(secs: u64) -> Duration {
    let secs = if secs == 0 { DEFAULT_SETTLE_SECS } else { secs };
    Duration::from_secs(secs.clamp(1, MAX_SETTLE_SECS))
}

/// Start one wave of members concurrently and return their results in input
/// order. Each spawn takes its own registry lock and drops it before
/// `tmux new-session`, so the slow part runs in parallel while the
/// check-then-record sequence stays serialised.
fn spawn_batch(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    batch: Vec<(usize, SpawnRequest)>,
) -> Vec<(usize, String, Result<super::Spawned, String>)> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = batch
            .into_iter()
            .map(|(index, request)| {
                let name = request.name.trim().to_string();
                scope.spawn(move || {
                    let result = spawn(root, cfg, tmux, &request);
                    (index, name, result)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a spawn thread must not panic"))
            .collect()
    })
}

/// Start the team in streaming order: as many as the plan allows, then wait
/// for one to settle, then the next. See `spawn_team`.
pub(crate) fn launch_streaming(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    requests: Vec<SpawnRequest>,
    plan: &StreamPlan,
    timeout: Duration,
    out: &mut TeamSpawned,
) {
    let mut slots: Vec<Option<SpawnRequest>> = requests.into_iter().map(Some).collect();
    let deadline = std::time::Instant::now() + timeout;
    let mut next = 0usize;
    // In-flight members as (index, name): the slot is taken when a member
    // starts, so the name has to be carried alongside the index.
    let mut running: Vec<(usize, String)> = Vec::new();
    while next < slots.len() || !running.is_empty() {
        let in_flight: Vec<usize> = running.iter().map(|(index, _)| *index).collect();
        let ready = ready_to_start(plan, &in_flight, next);
        if !ready.is_empty() {
            let batch: Vec<(usize, SpawnRequest)> = ready
                .iter()
                .map(|&index| {
                    (
                        index,
                        slots[index].take().expect("a member starts at most once"),
                    )
                })
                .collect();
            next = ready[ready.len() - 1] + 1;
            // A whole wave starts concurrently; the cap still bounds how
            // many sessions are being created at once.
            for (index, name, result) in spawn_batch(root, cfg, tmux, batch) {
                match result {
                    Ok(spawned) => {
                        // A member without its task will never settle, so
                        // it must not hold a slot.
                        if spawned.undelivered.is_none() {
                            running.push((index, name));
                        }
                        out.created.push(spawned);
                    }
                    Err(e) => out.failed.push((name, e)),
                }
            }
        }
        if running.is_empty() && next >= slots.len() {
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
        // The settle budget is a deadline, not a "no progress" signal: once it
        // passed, the members that never started are `deferred`, whatever the
        // last poll also settled. Starting another wave here overran the
        // caller's budget by a whole spawn.
        if hit_timeout {
            break;
        }
    }
    for slot in slots.iter().skip(next).flatten() {
        out.deferred.push(slot.name.trim().to_string());
    }
}
