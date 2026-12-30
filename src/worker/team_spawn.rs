use super::{
    build_brief, build_envs, check_name, depth_in, descendants_from, is_finished_status,
    launch_vars, plan_stream, prepare, ready_to_start, refresh_statuses_full, request_parent,
    reserved_error, reserved_sessions, resolve_harness, resolve_objective, resolve_working_dir,
    session_name, session_slug, socket_ref, start, tmux_for, MachineVars, Prepared, Reservation,
    SpawnRequest, Spawned, StreamBudget, StreamPlan, TeamSpawned, MAX_TEAM,
};
use crate::config::Config;
use crate::registry::{Listing, Worker};
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How many members are recorded together, then launched at the same time. A
/// record says that its launch has begun, and that mark expires, so a member
/// that has to wait for a free thread must not have one yet.
const MAX_LAUNCHES: usize = 8;

/// How many pending members are recorded under one lock, and the pause between
/// two such groups: see [`record_pending`].
const PENDING_CHUNK: usize = 32;
const PENDING_PAUSE: Duration = Duration::from_millis(60);

/// The pause between two looks at the started members.
const POLL: Duration = Duration::from_millis(250);

/// How long finished members may block the stream before mx says so. A harness
/// that exits by itself after its report needs a moment to do it.
const IDLE_WARN: Duration = Duration::from_secs(5);

/// How long the stream waits for a finished member's process to end when
/// nothing else can make room. It is long enough for a caller that kills its
/// workers one by one, and it keeps the others from blocking for the whole
/// stream timeout on something that may never happen.
const IDLE_GRACE: Duration = Duration::from_secs(120);

/// What a started member still uses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Usage {
    /// It works on its task: it holds a slot and its memory.
    Running,
    /// It reported, or never got its task, but its process is still there: it
    /// holds its memory only.
    Idle,
    /// Its process ended.
    Gone,
}

struct Started {
    index: usize,
    name: String,
    /// A restart keeps it, and a new worker under the same name does not.
    created: u64,
    /// The task never reached the pane, so no report will come.
    undelivered: bool,
    usage: Usage,
    /// `close_done` could not close the session; it is not tried again.
    close_failed: bool,
}

/// Read again what every started member uses. All of them are judged each
/// time: a finished worker that gets a new message runs again, and so does one
/// that was restarted.
///
/// With `close_done`, the session of a member that reported `done` is closed.
/// Only `done`: an `error` can be a guess made from the screen, and its pane
/// is the evidence. A member that still has unfinished children is left alone,
/// or they would report to nobody.
fn observe(
    root: &Path,
    cfg: &Config,
    started: &mut [Started],
    close_done: bool,
    prev: &mut Option<Listing>,
) {
    // A registry that cannot be read is not an empty one: keep the last answer
    // and let the caller try again.
    let Ok(Listing {
        pass, mut workers, ..
    }) = crate::registry::list_snapshot(root, prev.take())
    else {
        return;
    };
    let (warning, panes) = refresh_statuses_full(root, Some(cfg), &mut workers, true);
    if let Some(warning) = warning {
        crate::log::warning("team settle", &warning);
    }
    for member in started.iter_mut() {
        let Some(worker) = workers
            .iter()
            .find(|w| &*w.name == member.name.as_str() && w.created == member.created)
        else {
            member.usage = Usage::Gone;
            continue;
        };
        // A server that did not answer says nothing about the process.
        let alive = panes.get(socket_ref(worker)).is_none_or(|by| {
            by.iter()
                .any(|((session, _), pane)| *session == *worker.session && pane.alive)
        });
        // Between the two sessions of a restart there is no process to see.
        member.usage = if worker.is_starting() {
            Usage::Running
        } else if !alive {
            Usage::Gone
        } else if member.undelivered || is_finished_status(&worker.status) {
            Usage::Idle
        } else {
            Usage::Running
        };
        if close_done
            && member.usage == Usage::Idle
            && &*worker.status == "done"
            && !member.close_failed
            && descendants_from(&workers, &worker.name)
                .iter()
                .all(|child| is_finished_status(&child.status))
        {
            match tmux_for(worker).kill_session(&worker.session) {
                Ok(()) => member.usage = Usage::Gone,
                Err(e) => {
                    member.close_failed = true;
                    crate::log::warning(
                        "spawn-team",
                        &format!(
                            "cannot close the session of `{}`: {}",
                            display_safe(&worker.name, false),
                            display_safe(&e, false)
                        ),
                    );
                }
            }
        }
    }
    *prev = Some(Listing {
        pass,
        steady: false,
        workers,
    });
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
        // A few digits, never the longest part of a launch.
        0,
        &brief,
        &tmux.socket,
    );
    crate::tmux::check_launch_size(&command, &envs)
}

/// Refuse a member whose own fields are not usable.
fn check_members(root: &Path, cfg: &Config, requests: &[SpawnRequest]) -> Result<(), String> {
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
    Ok(())
}

/// Put the one directory of the team in every request.
fn resolve_team_dir(root: &Path, requests: &mut [SpawnRequest]) -> Result<(), String> {
    // Each path is resolved before the comparison, so that two spellings of
    // one directory are the same, and a member that names none runs in `root`.
    let mut team_dir: Option<PathBuf> = None;
    for request in requests {
        let dir = resolve_working_dir(request.dir.as_deref().unwrap_or(root))?;
        if team_dir.as_ref().is_some_and(|first| *first != dir) {
            return Err("every member of a team must run in the same directory".to_string());
        }
        request.dir = Some(dir.clone());
        team_dir = Some(dir);
    }
    Ok(())
}

/// Refuse a name or a session that somebody has, or that two members share. The
/// caller holds the registry lock, and `existing` is what it listed under it.
fn check_names_free(
    root: &Path,
    requests: &[SpawnRequest],
    sessions: &[String],
    existing: &[Worker],
    open_sessions: &[String],
) -> Result<(), String> {
    let reserved = reserved_sessions(root);
    for (i, session) in sessions.iter().enumerate() {
        if reserved.contains(session) {
            return Err(reserved_error(requests[i].name.trim()));
        }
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
            return Err(format!("worker `{name}` already exists; choose another name, or remove it with `mx worker kill {name} --forget`"));
        }
        let tmux_session = &sessions[i];
        if open_sessions.contains(tmux_session) {
            return Err(format!(
                "tmux session `{}` already exists but is not tracked; close it or choose another name",
                display_safe(tmux_session, false)
            ));
        }
    }
    Ok(())
}

fn check_depths(
    cfg: &Config,
    requests: &[SpawnRequest],
    existing: &[Worker],
) -> Result<(), String> {
    // Each member is checked against its OWN parent: a direct caller of the
    // pub `spawn_team` may pass heterogeneous parents, and the pre-flight must
    // match what each member's spawn will enforce.
    for request in requests {
        let parent = request.parent.clone().unwrap_or_default();
        let depth = if parent.is_empty() {
            0
        } else {
            depth_in(existing, &parent) + 1
        };
        if depth > cfg.general.max_depth {
            return Err(format!(
                "worker `{}`: nesting limit reached (max_depth = {}); ask the orchestrator to spawn this team",
                display_safe(request.name.trim(), false),
                cfg.general.max_depth
            ));
        }
    }
    Ok(())
}

/// Spawn several workers for one objective in a single call.
///
/// Everything that can be checked without touching tmux is checked first, for
/// every member, before the first session exists: a tmux session cannot be
/// rolled back, so a batch that fails halfway leaves live workers behind. The
/// return value says exactly which of them were created, and the caller
/// decides whether a partial team is useful.
///
/// The budget is optional, and with none every member starts without waiting
/// for another one to finish. With one, the members start in spec order, at
/// most `cap` working at a time and only while the declared memory of the
/// processes still there adds up to the budget. The call returns once, with
/// one report, as soon as the last member is launched; when the stream has to
/// stop before that, the members it did not start are in `deferred`.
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
    check_members(root, cfg, &requests)?;
    resolve_team_dir(root, &mut requests)?;
    // One listing answers for the whole team instead of one probe per member
    // under the lock.
    let open_sessions = tmux
        .sessions_state()
        .map_err(|e| format!("cannot list the tmux sessions: {}", display_safe(&e, false)))?;
    let sessions: Vec<String> = requests
        .iter()
        .map(|r| session_name(cfg, &session_slug(r.name.trim(), 36)))
        .collect();
    let machine = MachineVars::new();
    for (i, request) in requests.iter().enumerate() {
        check_member_launch(root, cfg, tmux, request, &sessions[i], &machine)
            .map_err(|e| format!("{}: {e}", member_label(i, request)))?;
    }
    // One transaction for the names of the whole team: from here to the drop of
    // the lock, they are checked, then taken.
    let lock = crate::registry::lock(root)?;
    let existing = crate::registry::list(root)?;
    check_names_free(root, &requests, &sessions, &existing, &open_sessions)?;
    check_depths(cfg, &requests, &existing)?;
    let mut launch = TeamSpawned::default();
    let mut reservation = Reservation::new(root, sessions)?;
    drop(lock);
    if requests.iter().all(|request| request.pending) {
        record_pending(root, cfg, tmux, &requests, &mut reservation, &mut launch);
        return Ok(launch);
    }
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
            budget.close_done,
            &mut reservation,
            &mut launch,
        );
    } else {
        let batch: Vec<(usize, SpawnRequest)> = requests.into_iter().enumerate().collect();
        for (_, name, result) in spawn_batch(root, cfg, tmux, &batch) {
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

/// Prepare a group of members and record them, for one registry lock, one
/// listing and one append to the event log. Returns what became of each, in
/// input order.
///
/// A member that cannot be prepared concerns nobody else. A record that cannot
/// be written stops the group: no record of it stays.
fn record_group<'a>(
    root: &Path,
    cfg: &'a Config,
    tmux: &Tmux,
    requests: &[&SpawnRequest],
) -> Vec<Result<Prepared<'a>, String>> {
    let held =
        crate::registry::lock(root).and_then(|lock| Ok((lock, crate::registry::list(root)?)));
    let (_lock, mut existing) = match held {
        Ok(held) => held,
        Err(e) => return requests.iter().map(|_| Err(e.clone())).collect(),
    };
    let mut group: Vec<Result<Prepared<'a>, String>> = requests
        .iter()
        .map(|request| {
            let prepared = prepare(root, cfg, tmux, request, &existing, None)?;
            // The next one sees it, as it would in a listing of its own.
            existing.push(prepared.agent.clone());
            Ok(prepared)
        })
        .collect();
    // The launch begins now, however long a slow tmux made the others take.
    let now = crate::util::now_secs();
    for prepared in group.iter_mut().flatten() {
        if let Some(at) = &mut prepared.agent.launch.starting {
            *at = now;
        }
    }
    let agents: Vec<&Worker> = group.iter().flatten().map(|p| &p.agent).collect();
    if let Err(e) = crate::registry::save_new(root, &agents) {
        for member in &mut group {
            if let Ok(prepared) = member {
                *member = Err(prepared.save_error(&e));
            }
        }
    }
    group
}

/// Record a team that waits for approval. Nothing is launched, so a group can
/// be larger than a wave. The pause after it is longer than the interval at
/// which a waiting process tries the lock again, so that a large team does not
/// keep everybody else out until they give up.
fn record_pending(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    requests: &[SpawnRequest],
    reservation: &mut Reservation,
    out: &mut TeamSpawned,
) {
    for (at, some) in requests.chunks(PENDING_CHUNK).enumerate() {
        if at > 0 {
            std::thread::sleep(PENDING_PAUSE);
        }
        let group = record_group(root, cfg, tmux, &some.iter().collect::<Vec<_>>());
        for (request, member) in some.iter().zip(group) {
            match member.and_then(|prepared| start(root, cfg, tmux, prepared, None)) {
                Ok(spawned) => out.created.push(spawned),
                Err(e) => out.failed.push((request.name.trim().to_string(), e)),
            }
        }
        reservation.release(root, some.len());
    }
}

/// How long a stream may take in all, from its first launch to its last. It is
/// not a limit per member, and it does not cover the work of the members
/// launched last: nothing waits for them. A batch run can take an hour, so the
/// default is generous; `--stream-timeout` is the caller's own bound.
pub(crate) const DEFAULT_SETTLE_SECS: u64 = 3600;
/// Upper bound on one stream, so a typo cannot wedge a caller for a day.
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

/// Start members in waves of [`MAX_LAUNCHES`] and return their results in input
/// order. The members of a wave are recorded together, under one lock that is
/// dropped before their sessions are created in parallel.
fn spawn_batch(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    batch: &[(usize, SpawnRequest)],
) -> Vec<(usize, String, Result<Spawned, String>)> {
    let mut out = Vec::with_capacity(batch.len());
    for wave in batch.chunks(MAX_LAUNCHES) {
        let requests: Vec<&SpawnRequest> = wave.iter().map(|(_, request)| request).collect();
        let group = record_group(root, cfg, tmux, &requests);
        let results = run_bounded(group, |member| start(root, cfg, tmux, member?, None));
        for ((index, request), result) in wave.iter().zip(results) {
            let result = result.unwrap_or_else(|| Err("mx panicked while starting it".to_string()));
            out.push((*index, request.name.trim().to_string(), result));
        }
    }
    out
}

/// Start the team in streaming order: as many as the plan allows, then the
/// next ones as room appears, until the last member is launched. See
/// `spawn_team`.
#[expect(
    clippy::too_many_arguments,
    reason = "one caller, which holds each of them as a separate value"
)]
fn launch_streaming(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    requests: Vec<SpawnRequest>,
    plan: &StreamPlan,
    timeout: Duration,
    close_done: bool,
    reservation: &mut Reservation,
    out: &mut TeamSpawned,
) {
    let deadline = Instant::now() + timeout;
    let mut waiting = requests.into_iter().enumerate().peekable();
    let mut started: Vec<Started> = Vec::new();
    let mut prev: Option<Listing> = None;
    // Since when only finished members block the stream, and whether mx said so.
    let mut blocked: Option<Instant> = None;
    let mut warned = false;
    while let Some(&(next, _)) = waiting.peek() {
        if Instant::now() >= deadline {
            out.stopped = Some("the stream timeout passed".to_string());
            break;
        }
        let using = |usage: Usage| -> Vec<usize> {
            started
                .iter()
                .filter(|member| member.usage == usage)
                .map(|member| member.index)
                .collect()
        };
        let (running, idle) = (using(Usage::Running), using(Usage::Idle));
        let ready = ready_to_start(plan, &running, &idle, next);
        if ready.is_empty() {
            if running.is_empty() {
                let since = *blocked.get_or_insert_with(Instant::now);
                let holders = || {
                    started
                        .iter()
                        .filter(|member| member.usage == Usage::Idle)
                        .map(|member| display_safe(&member.name, false))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                if since.elapsed() >= IDLE_GRACE {
                    out.stopped = Some(format!(
                        "no memory left: the sessions of finished members are still open ({})",
                        holders()
                    ));
                    break;
                }
                if since.elapsed() >= IDLE_WARN && !warned {
                    warned = true;
                    crate::log::warning(
                        "spawn-team",
                        &format!(
                            "waiting for memory: finished members keep their process ({}); close them with `mx worker kill NAME`, or start the team with --close-done",
                            holders()
                        ),
                    );
                }
            } else {
                blocked = None;
            }
            std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
            observe(root, cfg, &mut started, close_done, &mut prev);
            continue;
        }
        blocked = None;
        let batch: Vec<(usize, SpawnRequest)> = waiting.by_ref().take(ready.len()).collect();
        for (index, name, result) in spawn_batch(root, cfg, tmux, &batch) {
            match result {
                Ok(spawned) => {
                    let undelivered = spawned.undelivered.is_some();
                    started.push(Started {
                        index,
                        name,
                        created: spawned.agent.created,
                        undelivered,
                        usage: if undelivered {
                            Usage::Idle
                        } else {
                            Usage::Running
                        },
                        close_failed: false,
                    });
                    out.created.push(spawned);
                }
                Err(e) => out.failed.push((name, e)),
            }
        }
        reservation.release(root, ready.len());
    }
    out.deferred
        .extend(waiting.map(|(_, request)| request.name.trim().to_string()));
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
