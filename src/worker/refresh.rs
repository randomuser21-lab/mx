use super::{
    approval_deadline, is_idle, keep_observed, maybe_retry_turn_failure, set_approval_deadline,
    set_health, socket_ref, sweep_approvals, take_observed, Health, ObservedMap, Pane, PaneCheck,
};
use crate::config::Config;
use crate::registry::{can_transition, TransitionVia, Worker};
use crate::tmux::{Tmux, PLACEHOLDER};
use crate::util::display_safe;
use std::path::Path;

/// Per-socket pane liveness snapshot: socket -> (session, pane id) -> pane.
pub(super) type PaneSnapshot =
    std::collections::HashMap<String, std::collections::HashMap<(String, String), Pane>>;
/// Full refresh result: warning and the pane snapshot.
type RefreshFull = (Option<String>, PaneSnapshot);

/// A forward step of the wall clock this large (seconds) is a correction, not
/// time that passed.
const CLOCK_JUMP_SECS: u64 = 60;

/// The wall clock beside a clock nobody can set, in seconds.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ClockMark {
    boot: String,
    uptime: u64,
    wall: u64,
}

impl ClockMark {
    fn now() -> Option<ClockMark> {
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
        Some(ClockMark {
            boot: boot.trim().to_string(),
            uptime: uptime.split('.').next()?.parse().ok()?,
            wall: crate::util::now_secs(),
        })
    }

    fn parse(text: &str) -> Option<ClockMark> {
        let mut fields = text.split_whitespace();
        Some(ClockMark {
            boot: fields.next()?.to_string(),
            uptime: fields.next()?.parse().ok()?,
            wall: fields.next()?.parse().ok()?,
        })
    }

    /// How far the wall clock was set forward between `self` and `now`; `None`
    /// when it was not, or when a reboot in between leaves nothing to compare.
    fn jump_to(&self, now: &ClockMark) -> Option<u64> {
        let passed = now.uptime.checked_sub(self.uptime)?;
        let jump = now.wall.checked_sub(self.wall.checked_add(passed)?)?;
        (self.boot == now.boot && jump > CLOCK_JUMP_SECS).then_some(jump)
    }
}

/// Move the deadlines of the pending approval requests along with a wall clock
/// that was set forward, which would otherwise expire them all at once.
///
/// The mark to compare with is written by the first refresh that sees a pending
/// request, so a jump before that one goes unnoticed.
fn absorb_clock_jump(root: &Path, cfg: &Config, workers: &[Worker]) {
    if !workers.iter().any(|w| &*w.status == "pending") {
        return;
    }
    let path = crate::util::project_state_dir(root).join("approvals.clock");
    let read = || {
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| ClockMark::parse(&text))
    };
    let Some(now) = ClockMark::now() else {
        return;
    };
    let settled = |mark: &Option<ClockMark>| {
        mark.as_ref()
            .is_some_and(|mark| mark.boot == now.boot && mark.jump_to(&now).is_none())
    };
    if settled(&read()) {
        return;
    }
    let Ok(_lock) = crate::registry::lock(root) else {
        return;
    };
    // Another process may have moved the deadlines meanwhile.
    let mark = read();
    if settled(&mark) {
        return;
    }
    if let Some(jump) = mark.and_then(|mark| mark.jump_to(&now)) {
        let fallback = cfg.general.approve_timeout_secs;
        for worker in workers.iter().filter(|w| &*w.status == "pending") {
            // Asked for after the jump: its deadline is right already.
            if worker.updated > now.wall - jump {
                continue;
            }
            let deadline = approval_deadline(root, &worker.name)
                .or_else(|| (fallback > 0).then(|| worker.updated.saturating_add(fallback)));
            if let Some(deadline) = deadline {
                let moved = Some(deadline.saturating_add(jump));
                if let Err(e) = set_approval_deadline(root, &worker.name, moved) {
                    crate::log::warning("approve clock", &e);
                    return;
                }
            }
        }
        crate::log::warning(
            "approve",
            &format!("the clock went forward by {jump}s; approval deadlines moved with it"),
        );
    }
    let text = format!("{} {} {}\n", now.boot, now.uptime, now.wall);
    if let Err(e) = crate::util::atomic_write(&path, &text) {
        crate::log::warning("approve clock", &e.to_string());
    }
}

/// Recompute statuses from tmux snapshots. The CLI, the dashboard and the feed all call this, so
/// the same record does not read "running" on one surface and "exited" on
/// another.
///
/// This one is for a caller that refreshes again and again on one thread: it
/// also looks for turns that keep failing ([`PaneCheck::Turns`]). A command
/// that refreshes once uses [`refresh_statuses_once`].
pub(crate) fn refresh_statuses(
    root: &Path,
    cfg: Option<&Config>,
    workers: &mut [Worker],
    complete: bool,
) -> Option<String> {
    let (warning, _panes) = refresh_statuses_full(root, cfg, workers, complete);
    warning
}

/// [`refresh_statuses`] for a caller that looks once.
pub(crate) fn refresh_statuses_once(
    root: &Path,
    cfg: Option<&Config>,
    workers: &mut [Worker],
    complete: bool,
) -> Option<String> {
    refresh_statuses_checking(root, cfg, workers, complete, &|_| PaneCheck::Quiet).0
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
    refresh_statuses_checking(root, cfg, workers, complete, &|_| PaneCheck::Turns)
}

/// Like [`refresh_statuses_full`], but `check` says for each worker how much of
/// its pane is worth reading.
pub(crate) fn refresh_statuses_checking(
    root: &Path,
    cfg: Option<&Config>,
    workers: &mut [Worker],
    complete: bool,
    check: &dyn Fn(&Worker) -> PaneCheck,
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
        absorb_clock_jump(root, cfg, workers);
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
    // Session-name index over the pane snapshot: workers do not carry a
    // pane id, and scanning every pane of the socket per worker was
    // O(workers * panes) on each refresh tick. Keep the freshest pane when
    // two rows share a session name (defensive, as before), and whether it is
    // the only one.
    let pane_index: HashMap<String, HashMap<&str, (&str, &Pane, bool)>> = panes
        .iter()
        .map(|(socket, by)| {
            let mut by_session: HashMap<&str, (&str, &Pane, bool)> =
                HashMap::with_capacity(by.len());
            for ((session, id), pane) in by {
                by_session
                    .entry(session.as_str())
                    .and_modify(|(shown, freshest, alone)| {
                        *alone = false;
                        if pane.activity > freshest.activity {
                            (*shown, *freshest) = (id, pane);
                        }
                    })
                    .or_insert((id, pane, true));
            }
            (socket.clone(), by_session)
        })
        .collect();
    let warning = tmux_warning;
    let now = crate::util::now_secs();
    // The workers whose state this pass could judge, with the status it found
    // them in, for the event log.
    let mut seen: Vec<(usize, std::sync::Arc<str>)> = Vec::with_capacity(workers.len());
    // Only what this pass visits is kept, so a worker that is gone is forgotten.
    let mut before = take_observed();
    let mut kept = ObservedMap::with_capacity(before.len());
    for (at, worker) in workers.iter_mut().enumerate() {
        let previous_status = worker.status.clone();
        let socket = socket_ref(worker);
        // Lookup stays by session: a worker's record does not carry a pane
        // id. Session names are unique per server, so one row matches in
        // practice; the index kept the freshest activity stamp if not.
        let (pane_id, pane, alone) = pane_index
            .get(socket)
            .and_then(|by| by.get(worker.session.as_ref()))
            .map_or(("", None, false), |(id, pane, alone)| {
                (*id, Some(*pane), *alone)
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
        // A launch writes its record before its session exists: until then a
        // missing pane is not an exit, and must not reach the event log or the
        // finish hook.
        if worker.is_starting() {
            worker.health = Health::Unknown;
            worker.last_output_secs = None;
            continue;
        }
        // A worker without a live pane is not in `kept`: a relaunch may bring
        // the same incarnation back.
        let check = check(worker);
        let key = worker.incarnation_key();
        let mut observed = before.remove(&key).unwrap_or_default();
        observed.begin(pane_id, pane, alone);
        if !session_present {
            if can_transition(&worker.status, "exited", TransitionVia::Refresh) {
                worker.status = "exited".into();
            }
            set_health(worker, &mut observed, pane, check, now);
            seen.push((at, previous_status));
            continue;
        }
        if !pane_live {
            if can_transition(&worker.status, "exited", TransitionVia::Refresh) {
                worker.status = "exited".into();
            }
        } else if &*worker.status == "exited"
            && can_transition(&worker.status, "waiting", TransitionVia::Refresh)
        {
            // An earlier pass wrote `exited` on this list only; the record
            // still has the status the worker left off with.
            worker.status = match crate::registry::find(root, &worker.name) {
                Ok(Some(live)) if live.same_incarnation(worker) && &*live.status != "exited" => {
                    live.status
                }
                _ => "waiting".into(),
            };
        }
        // The launcher died, or could not write, once the harness was up.
        if worker.launch.starting.is_some()
            && pane.is_some_and(|pane| pane.alive && &*pane.command != PLACEHOLDER)
        {
            let cleared =
                crate::registry::update(root, worker, |live| live.clear_launch_marks(false));
            if let Ok(Some(live)) = cleared {
                worker.launch = live.launch;
            }
        }
        set_health(worker, &mut observed, pane, check, now);
        // After the health pass (so a terminal verdict is not overwritten),
        // give a wedged turn a bounded retry before declaring it failed.
        if check == PaneCheck::Turns {
            maybe_retry_turn_failure(root, worker, &mut observed, pane, now, cfg);
        }
        if pane_live {
            kept.insert(key, observed);
        }
        seen.push((at, previous_status));
    }
    keep_observed(kept);
    crate::registry::events::observe(root, workers, &seen, cfg);
    // Derive the idle visibility signal last, so it sees the activity clock
    // `set_health` just refreshed. Nothing here is persisted: `status` stays
    // `running` and only `status_label` reads `idle` to surface `waiting`.
    let idle_timeout_secs = cfg.map_or(0, |c| c.general.idle_timeout_secs);
    for worker in workers.iter_mut() {
        worker.idle = is_idle(worker, idle_timeout_secs, now);
    }
    (warning, panes)
}

#[cfg(test)]
mod tests {
    use super::ClockMark;

    #[test]
    fn only_a_clock_set_forward_is_a_jump() {
        let mark = |boot: &str, uptime, wall| ClockMark {
            boot: boot.to_string(),
            uptime,
            wall,
        };
        let start = mark("a", 100, 1_000);
        assert_eq!(start.jump_to(&mark("a", 400, 1_300)), None);
        assert_eq!(start.jump_to(&mark("a", 100, 1_060)), None);
        assert_eq!(start.jump_to(&mark("a", 400, 9_300)), Some(8_000));
        assert_eq!(start.jump_to(&mark("a", 400, 900)), None);
        assert_eq!(start.jump_to(&mark("b", 10, 9_300)), None);
    }
}
