use super::{Pane, sweep_approvals, socket_ref, Health, set_health, maybe_retry_turn_failure, is_idle};
use crate::config::Config;
use crate::registry::{can_transition, TransitionVia, Worker};
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;

/// Per-socket pane liveness snapshot: socket -> (session, pane id) -> pane.
type PaneSnapshot = std::collections::HashMap<String, std::collections::HashMap<(String, String), Pane>>;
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
pub(crate) fn refresh_statuses(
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
    sockets.sort_unstable();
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
    // Session + pane id -> pane, per server. The key carries the pane's
    // stable tmux id (`%N`) so two rows sharing a session name — a
    // respawn that landed inside this snapshot, which a session-only key
    // would let silently overwrite — are distinct entries, and an
    // id-less listing (an older tmux, an omitted column) still keys, by
    // its empty id, exactly as the session-only map did before.
    let mut panes: HashMap<String, HashMap<(String, String), Pane>> = HashMap::new();
    for (socket, listed) in panes_by_socket {
        let mut by_session = HashMap::with_capacity(listed.len());
        for (session, pane) in listed {
            by_session.insert(
                (session, pane.pane_id.clone()),
                Pane {
                    alive: !pane.dead,
                    activity: pane.activity,
                    command: pane.command.into(),
                },
            );
        }
        panes.insert(socket, by_session);
    }
    let warning = tmux_warning;
    let now = crate::util::now_secs();
    for worker in workers.iter_mut() {
        let socket = socket_ref(worker);
        // Lookup stays by session: a worker's record does not carry a pane
        // id. Session names are unique per server, so one row matches in
        // practice; if a snapshot ever carries more (defensive), the
        // freshest activity stamp is the pane that is alive now.
        let pane = panes.get(socket).and_then(|by| {
            let mut best: Option<&Pane> = None;
            for ((session, _), pane) in by {
                if **session == *worker.session {
                    best = match best {
                        Some(prev) if prev.activity >= pane.activity => Some(prev),
                        _ => Some(pane),
                    };
                }
            }
            best
        });
        if unavailable.contains(socket) {
            // An unreachable tmux server is unknown, not exited.
            worker.health = Health::Unknown;
            worker.last_output_secs = None;
            continue;
        }
        let pane_live = pane.is_some_and(|pane| pane.alive);
        let session_present = pane.is_some();
        // SPEC-01 §4 (Refresh): `can_transition` judges before any status
        // write. Only `running|waiting` may synthesize `exited` (and
        // `exited -> waiting` on a live pane); `pending` leaves only via
        // approve/deny/sweep, terminal statuses keep their own, and an
        // unknown status is left intact instead of silently becoming
        // `exited`. Health below - and the turn-failure retry on a present
        // pane - still run: a refused status write refuses only that write.
        if !session_present {
            if can_transition(&worker.status, "exited", TransitionVia::Refresh) {
                worker.status = "exited".into();
            }
            set_health(worker, pane, now);
            continue;
        }
        if !pane_live {
            if can_transition(&worker.status, "exited", TransitionVia::Refresh) {
                worker.status = "exited".into();
            }
        } else if &*worker.status == "exited"
            && can_transition(&worker.status, "waiting", TransitionVia::Refresh)
        {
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
    let idle_timeout_secs = cfg.map_or(0, |c| c.general.idle_timeout_secs);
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
    panes: &std::collections::HashMap<String, std::collections::HashMap<(String, String), Pane>>,
) -> std::collections::HashMap<String, u64> {
    let mut activity = std::collections::HashMap::with_capacity(workers.len());
    for worker in workers {
        let socket = socket_ref(worker);
        let Some(stamp) = panes
            .get(socket)
            .and_then(|by| {
                by.iter()
                    .filter(|((session, _), _)| **session == *worker.session)
                    .map(|(_, pane)| pane.activity)
                    .max()
            })
        else {
            continue;
        };
        activity.insert(worker.session.to_string(), stamp);
    }
    activity
}
