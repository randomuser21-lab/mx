use super::{
    caller_identity, check_restart_rights, harness_runs, launch, tmux_for, unknown_worker_error,
    Relaunch, SpawnRequest,
};
use crate::config::Config;
use crate::registry::{can_transition, TransitionVia, Worker};
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;

/// What a restart may replace. `None`/`false` keeps the recorded value.
pub(crate) struct RestartOptions {
    pub fresh: bool,
    pub model: Option<String>,
}

pub(crate) fn restart(
    root: &Path,
    cfg: &Config,
    name: &str,
    fresh: bool,
) -> Result<Worker, String> {
    let options = RestartOptions { fresh, model: None };
    restart_with(root, cfg, name, options)
}

/// Restart a worker with the requested replacements. An omitted option keeps
/// the recorded value.
///
/// Everything that can fail without stopping the harness is done first
/// (LC-03): [`launch`] closes the old session only once the new launch is
/// prepared and recorded. A failure before that leaves the live harness running
/// and its record untouched. A failure after it cannot bring the old harness
/// back: the previous record returns and the error says that its session was
/// stopped.
pub(crate) fn restart_with(
    root: &Path,
    cfg: &Config,
    name: &str,
    options: RestartOptions,
) -> Result<Worker, String> {
    let RestartOptions { fresh, model } = options;
    // Asks every tmux server, so before the lock.
    let caller = caller_identity(root);
    let lock = crate::registry::lock(root)?;
    let mut original =
        crate::registry::find(root, name)?.ok_or_else(|| unknown_worker_error(name))?;
    if caller.is_some() {
        check_restart_rights(caller.as_deref(), &crate::registry::list(root)?, name)?;
    }
    // The relaunch drops the report of the session it replaces: land it first,
    // so a launch that fails puts the record back with it.
    crate::registry::merge_status_channels_into(root, std::slice::from_mut(&mut original), false);
    // SPEC-01 Restart column, judged BEFORE any session is killed (LC-02):
    // a `pending` worker leaves only by approve/deny/sweep, a `denied` or
    // `killed` worker by nothing - respawning either here would resurrect
    // a refusal or a closed session. Settled `done`/`error`/`paused`
    // workers remain restartable: that revival is the legitimate one.
    if !can_transition(&original.status, "running", TransitionVia::Restart) {
        let legal_exit = match &*original.status {
            "pending" => {
                "approve, deny or let the approval sweep expire it, then start it from there"
            }
            "denied" => "a denied request cannot be restarted",
            "killed" => "a killed worker cannot be restarted; spawn a new one under a free name",
            _ => "only a running/waiting/done/error/paused/exited worker can be restarted",
        };
        return Err(format!(
            "worker `{}` is `{}`; it cannot be restarted: {}",
            display_safe(&original.name, false),
            display_safe(&original.status, false),
            legal_exit
        ));
    }
    if original.is_starting() {
        return Err(format!(
            "worker `{}` is still starting; retry in a moment",
            display_safe(&original.name, false)
        ));
    }
    let mut candidate = original.clone();
    check_relaunch(root, cfg, &candidate)?;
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
    let target = tmux_for(&candidate);
    let close = target.session_state(&candidate.session).map_err(|e| {
        format!(
            "cannot check tmux session `{}`: {}",
            display_safe(&candidate.session, false),
            display_safe(&e, false)
        )
    })?;
    // Nobody looked since a launcher died with the harness up: its task is there.
    if original.launch.starting.is_some() && harness_runs(&target, &original.session) {
        original.clear_launch_marks(false);
    }
    let relaunch = Relaunch {
        previous: &original,
        close,
    };
    // A restart is a NEW incarnation with a fresh token, so a snapshot of the
    // stopped harness can never be mistaken for it.
    respawn_record(root, cfg, &target, &candidate, fresh, None, lock, &relaunch)
}

/// What a relaunch needs from a record before anything else.
fn check_relaunch(root: &Path, cfg: &Config, worker: &Worker) -> Result<(), String> {
    if !worker.dir.is_dir() {
        return Err(format!(
            "working directory no longer exists: {}",
            display_safe(&worker.dir.display().to_string(), false)
        ));
    }
    if cfg.harness(&worker.harness).is_none() {
        return Err(format!(
            "harness `{}` is no longer configured; add it to {}",
            display_safe(&worker.harness, false),
            display_safe(
                &crate::util::project_config_path(root).display().to_string(),
                false
            )
        ));
    }
    Ok(())
}

/// Relaunch `worker`, the record in `relaunch` with what the caller changed in
/// it, under the registry lock the caller read that record with.
///
/// `incarnation` is the token to keep: a restore passes it, because the same
/// worker reattaches after a reboot, and a restart passes `None`.
#[expect(
    clippy::too_many_arguments,
    reason = "the relaunch contract is positional at both callers; a struct would only move the names"
)]
fn respawn_record(
    root: &Path,
    cfg: &Config,
    tmux: &Tmux,
    worker: &Worker,
    fresh: bool,
    incarnation: Option<String>,
    lock: crate::registry::RegistryLock,
    relaunch: &Relaunch<'_>,
) -> Result<Worker, String> {
    let request = SpawnRequest {
        name: worker.name.to_string(),
        harness: worker.harness.to_string(),
        task: worker.task.to_string(),
        dir: Some(worker.dir.to_path_buf()),
        resume: true,
        fresh,
        created: Some(worker.created),
        incarnation,
        orchestrator: Some(worker.orchestrator.to_string()),
        parent: Some(worker.parent.to_string()),
        objective: worker.objective.to_string(),
        model: worker.model.to_string(),
        memory_mb: None,
        pending: false,
        approve_timeout_secs: 0,
    };
    let existing = crate::registry::list(root)?;
    let spawned = launch(root, cfg, tmux, &request, &existing, lock, Some(relaunch))?;
    // The harness runs with nothing to do: the reason says how to resend it.
    match spawned.undelivered {
        Some(reason) => Err(reason),
        None => Ok(spawned.agent),
    }
}

pub(crate) struct Restored {
    pub name: String,
    pub outcome: RestoreOutcome,
}

pub(crate) enum RestoreOutcome {
    /// What was restored.
    Done(String),
    Failed(String),
    /// A launch of it began less than a minute ago. Most often another mx is
    /// still at it, so this is no failure; if that one died, a later restore
    /// starts the worker.
    Starting,
}

/// Recreate every worker whose tmux session vanished, parents first, so a
/// reboot can be recovered from the state directory alone.
pub(crate) fn restore(root: &Path, cfg: &Config) -> Result<Vec<Restored>, String> {
    // Several dashboards may start together after a reboot. The second one
    // waits here, then finds the sessions the first one opened.
    let state = crate::util::project_state_dir(root);
    let _restoring = crate::util::ensure_dir(&state)
        .and_then(|()| crate::util::lock_path(&state.join("restore.lock")))
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::TimedOut => {
                "another mx process is still restoring this project".to_string()
            }
            _ => format!(
                "cannot take the restore lock: {}",
                display_safe(&e.to_string(), false)
            ),
        })?;
    // `list` is already in tree order, so parents still come before children.
    // Sorting by the stored depth broke that for legacy records (depth 0).
    let mut workers = crate::registry::list(root)?;
    // A worker that reported its result just before the reboot is finished.
    crate::registry::merge_status_channels_into(root, &mut workers, true);
    let mut out = Vec::new();
    for worker in workers {
        // SPEC-01 Restore column (LC-02): only `running`/`waiting`/`exited`
        // may be auto-respawned. `pending` is skipped (postponed, not
        // launched) until approve/deny/sweep decides it - filtering here
        // makes the dashboard sweep->restore order safe either way, since
        // an expired pending is denied by the sweep and a live one is
        // never respawned behind the approver's back. Terminals stay
        // skipped, exactly as `is_terminal_status` already classified them.
        if !can_transition(&worker.status, "running", TransitionVia::Restore) {
            continue;
        }
        // Another process is launching it: its session is about to exist.
        if worker.is_starting() {
            out.push(Restored {
                name: worker.name.to_string(),
                outcome: RestoreOutcome::Starting,
            });
            continue;
        }
        let handle = tmux_for(&worker);
        match handle.session_state(&worker.session) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => {
                out.push(Restored {
                    name: worker.name.to_string(),
                    outcome: RestoreOutcome::Failed(format!(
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
        // The lock then goes to the launch, which replaces this very record.
        let locked = crate::registry::lock(root)
            .and_then(|lock| Ok((lock, crate::registry::find(root, &worker.name)?)));
        let (lock, current) = match locked {
            Ok((lock, Some(current)))
                if crate::registry::to_json(&current) == crate::registry::to_json(&worker) =>
            {
                (lock, current)
            }
            Ok(_) => continue,
            // The other workers do not pay for this one.
            Err(e) => {
                out.push(Restored {
                    name: worker.name.to_string(),
                    outcome: RestoreOutcome::Failed(e),
                });
                continue;
            }
        };
        let relaunch = Relaunch {
            previous: &current,
            close: false,
        };
        let outcome = check_relaunch(root, cfg, &current)
            .and_then(|()| {
                // Restore reattaches the same incarnation after a reboot.
                let token = Some(current.incarnation.to_string());
                respawn_record(root, cfg, &handle, &current, false, token, lock, &relaunch)
            })
            .map_or_else(RestoreOutcome::Failed, |w| {
                RestoreOutcome::Done(format!(
                    "{} ({})",
                    display_safe(&w.name, false),
                    display_safe(&w.session, false)
                ))
            });
        out.push(Restored {
            name: current.name.to_string(),
            outcome,
        });
    }
    Ok(out)
}
