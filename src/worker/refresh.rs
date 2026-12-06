use crate::config::Config;
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;
use super::*;

/// Per-socket pane liveness snapshot: socket -> session -> is-alive.
type PaneSnapshot = std::collections::HashMap<String, std::collections::HashMap<Box<str>, Pane>>;
/// Full refresh result: warning, per-worker activity, and the pane snapshot.
type RefreshFull = (
    Option<String>,
    std::collections::HashMap<String, u64>,
    PaneSnapshot,
);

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
) -> RefreshFull {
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
    let mut sockets: Vec<&str> = workers.iter().map(socket_ref).collect();
    sockets.sort();
    sockets.dedup();
    let mut panes_by_socket: HashMap<String, Vec<(String, crate::tmux::PaneInfo)>> = HashMap::new();
    let mut unavailable: HashSet<String> = HashSet::new();
    let mut tmux_warning = None;
    for socket in sockets {
        match Tmux::new(socket).panes_state() {
            Ok(panes) => {
                panes_by_socket.insert(socket.to_string(), panes);
            }
            Err(e) => {
                unavailable.insert(socket.to_string());
                if tmux_warning.is_none() {
                    tmux_warning = Some(format!(
                        "tmux sessions on `{}` unavailable: {}",
                        display_safe(socket, false),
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
    let mut prime_snapshots: HashMap<String, std::sync::Arc<crate::prime::Snapshot>> =
        HashMap::new();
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
        let socket = socket_ref(worker);
        let pane = panes.get(socket).and_then(|by| by.get(&*worker.session));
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
                    socket,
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
        if unavailable.contains(socket) {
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
pub(crate) fn pane_activity(
    workers: &[Worker],
    panes: &std::collections::HashMap<String, std::collections::HashMap<Box<str>, Pane>>,
) -> std::collections::HashMap<String, u64> {
    let mut activity = std::collections::HashMap::with_capacity(workers.len());
    for worker in workers {
        let socket = socket_ref(worker);
        let Some(stamp) = panes
            .get(socket)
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
pub fn prime_snapshot(
    cfg: &Config,
    harness_name: &str,
) -> Option<std::sync::Arc<crate::prime::Snapshot>> {
    let harness = cfg.harness(harness_name)?;
    Some(crate::prime::snapshot(harness))
}
