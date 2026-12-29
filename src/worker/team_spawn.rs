use super::{
    build_brief, build_envs, check_name, depth_in, is_finished_status, launch_vars, plan_stream,
    ready_to_start, refresh_statuses, request_parent, resolve_harness, resolve_objective,
    resolve_working_dir, session_name, session_slug, spawn, MachineVars, SpawnRequest, Spawned,
    StreamBudget, StreamPlan, TeamSpawned, MAX_TEAM,
};
use crate::config::Config;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How many members are launched at the same time. The launches share one
/// registry lock with a timeout, so an unbounded batch makes its own members
/// fail on it.
const MAX_LAUNCHES: usize = 8;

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
/// How an error names one member: its place in the spec and its name.
fn member_label(index: usize, request: &SpawnRequest) -> String {
    format!(
        "worker {} (`{}`)",
        index + 1,
        display_safe(request.name.trim(), false)
    )
}

/// Refuse a member whose launch no program can be started with. The command is
/// the one `spawn` builds, without the few arguments the harness driver adds:
/// asking the driver for them writes files for a member that may never start.
fn check_member_launch(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    request: &SpawnRequest,
    session: &str,
    depth: usize,
    machine: &MachineVars,
) -> Result<(), String> {
    let harness = resolve_harness(cfg, &request.harness, &request.model, root)?;
    let name = request.name.trim();
    let task = request.task.trim();
    let dir = request.dir.as_deref().unwrap_or(root);
    let parent = request_parent(request, name);
    let orchestrator = request.orchestrator.as_deref().unwrap_or("");
    let (objective_slug, objective_doc) = resolve_objective(root, &request.objective);
    let brief = build_brief(
        cfg,
        name,
        task,
        dir,
        session,
        orchestrator,
        &parent,
        root,
        &objective_slug,
        &objective_doc,
        machine,
    );
    let command = harness.build_command(&launch_vars(
        name,
        task,
        dir.to_str().unwrap_or(""),
        session,
        orchestrator,
        &parent,
        root.to_str().unwrap_or(""),
        &brief,
        &request.model,
        &[],
        machine,
        &objective_slug,
        &objective_doc,
    ));
    let envs = build_envs(
        name,
        session,
        orchestrator,
        root,
        &parent,
        depth,
        &brief,
        &tmux.socket,
    );
    crate::tmux::check_launch_size(&command, &envs)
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
    mut requests: Vec<SpawnRequest>,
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
        resolve_harness(cfg, &request.harness, &request.model, root)
            .map_err(|e| format!("{}: {e}", member_label(i, request)))?;
    }
    // Each path is resolved before the comparison, so that two spellings of
    // one directory are the same, and a member that names none runs in `root`.
    let mut team_dir: Option<PathBuf> = None;
    for request in &mut requests {
        let dir = resolve_working_dir(request.dir.as_deref().unwrap_or(root))?;
        if team_dir.as_ref().is_some_and(|first| *first != dir) {
            return Err("every member of a team must run in the same directory".to_string());
        }
        request.dir = Some(dir.clone());
        team_dir = Some(dir);
    }
    // One listing answers for the whole team instead of one probe per member
    // under the lock.
    let open_sessions = tmux
        .sessions_state()
        .map_err(|e| format!("cannot list the tmux sessions: {}", display_safe(&e, false)))?;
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
        if open_sessions.contains(tmux_session) {
            return Err(format!(
                "tmux session `{}` already exists but is not tracked; close it or choose another name",
                display_safe(tmux_session, false)
            ));
        }
    }
    // Each member is checked against its OWN parent: a direct caller of the
    // pub `spawn_team` may pass heterogeneous parents, and the pre-flight must
    // match what each member's spawn will enforce.
    let machine = MachineVars::new();
    for (i, request) in requests.iter().enumerate() {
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
        check_member_launch(root, cfg, tmux, request, &sessions[i], depth, &machine)
            .map_err(|e| format!("{}: {e}", member_label(i, request)))?;
    }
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
        let batch: Vec<(usize, SpawnRequest)> = requests.into_iter().enumerate().collect();
        for (_, name, result) in spawn_batch(root, cfg, tmux, batch) {
            match result {
                Ok(spawned) => launch.created.push(spawned),
                // A failure after the pre-flight is a real one (tmux refused
                // the session). The workers already created stay: closing them
                // would throw away work the caller paid for, and the report
                // names exactly what happened.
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

/// Run `job` on every item, on at most [`MAX_LAUNCHES`] threads, and return
/// the results in input order. `None` is an item whose job panicked, which only
/// a build that unwinds can see.
///
/// A thread that cannot be created costs nothing but speed: the others take
/// its share, and the calling thread takes what is left.
fn run_bounded<T: Send, R: Send>(items: Vec<T>, job: impl Fn(T) -> R + Sync) -> Vec<Option<R>> {
    use std::sync::{Mutex, PoisonError};
    let threads = items.len().min(MAX_LAUNCHES);
    let mut results: Vec<Option<R>> = items.iter().map(|_| None).collect();
    let queue = Mutex::new(items.into_iter().zip(results.iter_mut()));
    let drain = || loop {
        // The guard is dropped before the job runs.
        let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
        let Some((item, slot)) = next else { break };
        *slot = Some(job(item));
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map_while(|_| {
                std::thread::Builder::new()
                    .name("mx-launch".to_string())
                    .spawn_scoped(scope, drain)
                    .ok()
            })
            .collect();
        for handle in handles {
            // A panic is the missing result of its item, never the caller's.
            let _ = handle.join();
        }
        drain();
    });
    drop(queue);
    results
}

/// Start one wave of members, a few at a time, and return their results in
/// input order. Each spawn takes its own registry lock and drops it before
/// `tmux new-session`, so the slow part runs in parallel while the
/// check-then-record sequence stays serialised.
fn spawn_batch(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    batch: Vec<(usize, SpawnRequest)>,
) -> Vec<(usize, String, Result<Spawned, String>)> {
    let members: Vec<(usize, String)> = batch
        .iter()
        .map(|(index, request)| (*index, request.name.trim().to_string()))
        .collect();
    let results = run_bounded(batch, |(_, request)| spawn(root, cfg, tmux, &request));
    members
        .into_iter()
        .zip(results)
        .map(|((index, name), result)| {
            let result = result.unwrap_or_else(|| Err("mx panicked while starting it".to_string()));
            (index, name, result)
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_is_bounded_and_keeps_its_order() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let results = run_bounded((0..40).collect(), |n: usize| {
            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(2));
            now.fetch_sub(1, Ordering::SeqCst);
            assert_ne!(n, 7, "one job panics");
            n
        });
        let expected: Vec<Option<usize>> = (0..40).map(|n| (n != 7).then_some(n)).collect();
        assert_eq!(results, expected);
        assert!(most.into_inner() <= MAX_LAUNCHES);
    }
}
