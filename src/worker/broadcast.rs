use super::{is_finished_status, send_without_reopening, tmux_for};
use crate::registry::Worker;
use crate::tmux::Tmux;
use crate::util::display_safe;
use std::path::Path;

/// What one broadcast addresses: an objective, or the children of one worker.
#[derive(Clone, Debug, Default)]
pub(crate) enum BroadcastScope {
    #[default]
    All,
    Objective(String),
    Parent(String),
}

impl BroadcastScope {
    /// The scope as the (objective, parent) pair `scope_label` renders, so
    /// broadcast and wait name the same scope the same way.
    fn parts(&self) -> (Option<&str>, Option<&str>) {
        match self {
            BroadcastScope::All => (None, None),
            BroadcastScope::Objective(o) => (Some(o), None),
            BroadcastScope::Parent(p) => (None, Some(p)),
        }
    }
}

/// The outcome of one broadcast. `delivered` and `failed` carry one entry
/// per live target; the caller reports them, the registry carries nothing.
pub(crate) struct BroadcastResult {
    pub delivered: Vec<String>,
    pub failed: Vec<String>,
}

/// The caller and every ancestor of it: one name per pane on the chain a
/// reply already travels up. A broadcast is a message down the tree; a
/// target in this set would be the conversation talking to itself. The
/// chain walk stops at the first missing record or a link it has already
/// seen, so a parent loop costs at most one lap.
pub(crate) fn exclusion_set(all: &[Worker], caller: &str) -> std::collections::HashSet<String> {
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
pub(crate) fn in_scope(scope: &BroadcastScope, w: &Worker) -> bool {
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

/// The scope rendered the way `mx worker wait` names one, so the two share
/// a phrase for the same mistake. The scope is the (objective, parent) pair
/// both `broadcast` and `wait` resolve a selection from, so the combined
/// objective+parent case reads the same in both.
pub(crate) fn scope_label(objective: Option<&str>, parent: Option<&str>) -> String {
    match (objective, parent) {
        (Some(o), Some(p)) => format!(
            "objective `{}` and parent `{}`",
            crate::objective::slug(o),
            display_safe(p, false)
        ),
        (Some(o), None) => format!("objective `{}`", crate::objective::slug(o)),
        (None, Some(p)) => format!("parent `{}`", display_safe(p, false)),
        (None, None) => "the selector".to_string(),
    }
}

/// Why a snapshot target must not be sent to any more, judged on a
/// fresh read of its record taken immediately before its send.
///
/// The prescan snapshot (`registry::list` at the top of `broadcast`)
/// decides who is worth queueing; it does not get the last word on
/// whether a queued target is still that target. Between the snapshot
/// and a given thread's turn, the record may have been removed
/// (kill --forget), replaced by a new incarnation under the same name
/// (different session, socket, token or creation time), or settled/killed.
/// Acting on the snapshot then would type into the wrong pane, revive
/// a finished worker in all but status, or lose the target from the
/// report entirely. The caller turns `Some(reason)` into the target's
/// named `Failed:` entry without sending at all, so nothing
/// is resurrected or saved on this path.
///
/// Eligibility is not re-decided here: a worker already settled *in*
/// the snapshot (done/error/paused/denied/killed with a live pane)
/// was a settled target when the sender's scope was resolved, and
/// a broadcast still delivers to it without reopening it. Only a
/// transition *since* the snapshot — live at prescan, finished now —
/// makes the snapshot stale for that target.
fn snapshot_stale_reason(snapshot: &Worker, fresh: Option<&Worker>) -> Option<String> {
    let Some(fresh) = fresh else {
        return Some("disappeared since snapshot; not delivered".to_string());
    };
    if fresh.session != snapshot.session {
        return Some(format!(
            "session changed since snapshot (was `{}`, now `{}`); not delivered",
            display_safe(&snapshot.session, false),
            display_safe(&fresh.session, false)
        ));
    }
    if fresh.socket != snapshot.socket {
        return Some(format!(
            "session changed since snapshot (socket `{}` -> `{}`); not delivered",
            display_safe(&snapshot.socket, false),
            display_safe(&fresh.socket, false)
        ));
    }
    if !fresh.same_incarnation(snapshot) {
        // Session already matched above, so this is the token (or, on a
        // legacy pair, `created`): a successor recreated in the same
        // second under the same session is caught here, where the old
        // `created` check alone would have let the send through.
        return Some(format!(
            "record recreated since snapshot (incarnation changed, created {} -> {}); not delivered",
            snapshot.created, fresh.created
        ));
    }
    if !is_finished_status(&snapshot.status) && is_finished_status(&fresh.status) {
        if &*fresh.status == "killed" {
            return Some("killed since snapshot; not delivered".to_string());
        }
        return Some(format!(
            "settled since snapshot (now `{}`); not delivered",
            display_safe(&fresh.status, false)
        ));
    }
    None
}

/// One message to every live worker of a scope, concurrently.
///
/// The caller and its ancestors are never targets: an orchestrator
/// addressing its own team must not message itself, and a worker that
/// includes its own parent chain would talk to the conversation it is
/// already inside. A scope whose only matches are the caller or its
/// ancestors matches nothing, and `mx worker wait`'s precedent applies: an
/// error, not a quiet success a caller could read as "all done".
///
/// The sends run on bounded worker threads — at most 8, never more than
/// the targets — because every `send_text` waits out a measured 100 ms
/// Enter gap and a wide-enough fan-out would serialise for whole seconds
/// otherwise. The registry lock is held per send, never across the fan-out.
///
/// A dead target fails its own delivery (`name: not running`) instead of
/// shortening the list: a broadcast to nobody must not look like success.
///
/// The queued records are a snapshot: just before each thread sends, it
/// re-reads that target's record fresh and refuses the send — as a named
/// failure, never a silent skip — when the record has disappeared,
/// changed session/incarnation, or settled/been killed since the
/// snapshot (see `snapshot_stale_reason`). The final report is built
/// only from those per-target outcomes and the real send results,
/// sorted, so a target lost to the race is named in `Failed:` rather
/// than carried through as delivered on the snapshot's word.
pub(crate) fn broadcast(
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
    let (scope_objective, scope_parent) = scope.parts();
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
        if let std::collections::hash_map::Entry::Vacant(e) = live_panes.entry(socket) {
            // A socket that cannot be listed reads as "no live pane" (the
            // send re-checks the pane anyway), but the failure is logged:
            // a broadcast that delivered to nobody must say why.
            let listed = Tmux::new(e.key()).panes_state();
            if let Err(err) = &listed {
                crate::log::warning(
                    "broadcast",
                    &format!(
                        "cannot list panes on socket `{}`: {}",
                        display_safe(e.key(), false),
                        display_safe(err, false)
                    ),
                );
            }
            let listed = listed.map_or_default(|rows| {
                rows.into_iter()
                    .map(|(session, pane)| (session.into_boxed_str(), !pane.dead))
                    .collect()
            });
            e.insert(listed);
        }
    }
    for w in all {
        if !in_scope(scope, &w) || excluded.contains(&*w.name) {
            continue;
        }
        had_live = true;
        let socket = tmux_for(&w).socket;
        let live = live_panes.get(&socket).is_some_and(|rows| {
            rows.iter()
                .any(|(session, up)| *up && **session == *w.session)
        });
        if live {
            sendable.push(w);
        } else {
            failed.push(format!("{}: not running", w.name));
        }
    }

    if scoped && !had_live {
        return Err(format!(
            "no worker matches {}",
            scope_label(scope_objective, scope_parent)
        ));
    }
    if sendable.is_empty() {
        if scoped {
            // Every match was the caller chain or dead: for the caller the
            // scope is a self-addressed loop, and an entirely-dead scope
            // reads like a clean join the same way an empty one does.
            return Err(format!(
                "no worker matches {}",
                scope_label(scope_objective, scope_parent)
            ));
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
                        let mut q = queue
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        q.pop().map(|w| {
                            let from = caller.to_string();
                            (w, from)
                        })
                    };
                    let Some((w, from)) = next else { break };
                    // Fresh re-check of the snapshot record, immediately
                    // before this target's send: the prescan is seconds
                    // and a queue wait old by the time a late thread
                    // reaches it. A stale target never reaches
                    // the send, so it cannot be typed into, saved or
                    // resurrected here; it is reported by name below.
                    // The send keeps its own locked locate/save guard
                    // for races inside the send itself and stays the
                    // final arbiter of its outcome.
                    let outcome = match crate::registry::find(root, &w.name) {
                        Ok(fresh) => match snapshot_stale_reason(&w, fresh.as_ref()) {
                            Some(reason) => Err(reason),
                            None => send_without_reopening(root, &w.name, &from, message),
                        },
                        // A record that cannot even be re-read is not a
                        // target to guess at: fail this send by name
                        // instead of typing on a stale snapshot.
                        Err(e) => Err(e),
                    };
                    collected
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((w.name, outcome));
                });
            }
        });
        collected
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    for (name, outcome) in results {
        match outcome {
            Ok(_) => delivered.push(name.to_string()),
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    delivered.sort();
    failed.sort();
    Ok(BroadcastResult { delivered, failed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Health;
    fn worker(name: &str, parent: &str, objective: &str) -> Worker {
        Worker {
            incarnation: "".into(),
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
            depth: usize::from(!parent.is_empty()),
            socket: "".into(),
            model: "".into(),
            launch: crate::registry::Launch::default(),
            objective: crate::objective::slug(objective).into(),
            health: Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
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
        // Only depth-1 children: a deeper subtree is `mx worker children
        // --depth`'s job, not this scope.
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
    fn a_snapshot_target_matching_its_fresh_record_is_not_stale() {
        let snapshot = worker("alpha", "", "");
        // Unchanged, and live->live status movement, both send.
        assert_eq!(
            snapshot_stale_reason(&snapshot, Some(&snapshot.clone())),
            None
        );
        let mut waiting = snapshot.clone();
        waiting.status = "waiting".into();
        assert_eq!(snapshot_stale_reason(&snapshot, Some(&waiting)), None);
        assert_eq!(snapshot_stale_reason(&waiting, Some(&snapshot)), None);
    }

    #[test]
    fn a_snapshot_target_settled_since_the_prescan_is_stale() {
        let snapshot = worker("alpha", "", "");
        for (status, needle) in [
            ("done", "settled since snapshot"),
            ("error", "settled since snapshot"),
            ("paused", "settled since snapshot"),
            ("denied", "settled since snapshot"),
            ("killed", "killed since snapshot"),
        ] {
            let mut fresh = snapshot.clone();
            fresh.status = status.into();
            let reason = snapshot_stale_reason(&snapshot, Some(&fresh))
                .unwrap_or_else(|| panic!("{status} since the snapshot must be stale"));
            assert!(reason.contains(needle), "{status}: {reason}");
            assert!(reason.contains("not delivered"), "{status}: {reason}");
        }
    }

    #[test]
    fn a_target_settled_in_the_snapshot_itself_is_not_stale_for_that_alone() {
        // A broadcast delivers to a settled worker without reopening it: the
        // re-check validates the snapshot, so an already-settled
        // snapshot target whose fresh record is still settled sends.
        let snapshot = {
            let mut w = worker("alpha", "", "");
            w.status = "done".into();
            w
        };
        assert_eq!(
            snapshot_stale_reason(&snapshot, Some(&snapshot.clone())),
            None
        );
    }

    #[test]
    fn a_snapshot_target_disappeared_or_replaced_since_the_prescan_is_stale() {
        let snapshot = worker("alpha", "", "");
        let gone = snapshot_stale_reason(&snapshot, None).expect("disappeared target");
        assert!(gone.contains("disappeared since snapshot"), "{gone}");

        let mut new_session = snapshot.clone();
        new_session.session = "mx-alpha-next".into();
        let reason = snapshot_stale_reason(&snapshot, Some(&new_session)).expect("new session");
        assert!(
            reason.contains("session changed since snapshot"),
            "{reason}"
        );
        assert!(reason.contains("mx-alpha-next"), "{reason}");

        let mut recreated = snapshot.clone();
        recreated.created += 1;
        let reason = snapshot_stale_reason(&snapshot, Some(&recreated)).expect("recreated record");
        assert!(reason.contains("recreated since snapshot"), "{reason}");

        // Same second, same session, different token: a successor the
        // old `created` check alone would have let the send through.
        let mut tokened_snapshot = snapshot.clone();
        tokened_snapshot.incarnation = "a".repeat(32).into_boxed_str();
        let mut successor = tokened_snapshot.clone();
        successor.incarnation = "b".repeat(32).into_boxed_str();
        let reason = snapshot_stale_reason(&tokened_snapshot, Some(&successor))
            .expect("same-second successor");
        assert!(reason.contains("recreated since snapshot"), "{reason}");
        // Same token: still the snapshot's incarnation, not stale.
        assert_eq!(
            snapshot_stale_reason(&tokened_snapshot, Some(&tokened_snapshot.clone())),
            None
        );
    }

    #[test]
    fn a_no_match_scope_label_reads_like_waits() {
        // The exact phrase `mx worker wait` already prints for an empty scope,
        // so one mistake has one message everywhere.
        assert_eq!(
            scope_label(Some("Ship It!"), None),
            format!("objective `{}`", crate::objective::slug("Ship It!"))
        );
        assert_eq!(scope_label(None, Some("lead")), "parent `lead`");
        assert_eq!(
            scope_label(Some("Ship It!"), Some("lead")),
            format!(
                "objective `{}` and parent `lead`",
                crate::objective::slug("Ship It!")
            )
        );
        assert_eq!(scope_label(None, None), "the selector");
    }
}
