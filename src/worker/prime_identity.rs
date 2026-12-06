use crate::config::Config;
use crate::registry::Worker;
use crate::util::display_safe;
use std::path::{Path, PathBuf};
use super::*;

/// Poll the shared Prime daemon for the session this worker just created.
/// Discovery is bounded to ten seconds. Ambiguity is not resolved by picking a
/// row: the record stays without identity and a later refresh can retry.
pub(crate) fn discover_prime_identity(
    root: &Path,
    harness: &crate::config::Harness,
    agent: &Worker,
) -> (Option<(PathBuf, String)>, Option<String>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshot = crate::prime::snapshot_fresh(harness);
        if let Some(error) = snapshot.error.clone() {
            return (
                None,
                Some(format!(
                    "{} has no recorded Prime session yet: {}",
                    display_safe(&agent.name, false),
                    display_safe(&error, false)
                )),
            );
        }
        let claimed = claimed_prime_ids(root, &agent.name);
        match snapshot.discover(agent, agent.updated, &claimed) {
            crate::prime::Discovery::Found {
                session_id,
                session_file,
            } => return (Some((session_file, session_id)), None),
            crate::prime::Discovery::Ambiguous => {
                return (
                    None,
                    Some(format!(
                        "{}: several Prime sessions match; refusing to guess",
                        display_safe(&agent.name, false)
                    )),
                )
            }
            crate::prime::Discovery::None => {}
        }
        if std::time::Instant::now() >= deadline {
            return (
                None,
                Some(format!(
                    "{}: Prime session not discovered within 10s; will retry on refresh",
                    display_safe(&agent.name, false)
                )),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Prime ids already owned by other mx records. They must not be assigned to a
/// new worker in the same cwd.
pub fn claimed_prime_ids(root: &Path, exclude: &str) -> std::collections::HashSet<String> {
    let mut claimed = std::collections::HashSet::new();
    if let Ok(workers) = crate::registry::list(root) {
        for worker in workers.iter().filter(|w| &*w.name != exclude) {
            if let Some(id) = &worker.prime_session_id {
                claimed.insert(id.to_string());
            }
            if let Some(file) = &worker.prime_session_file {
                claimed.insert(file.to_string_lossy().to_string());
            }
        }
    }
    claimed
}

/// Passive identity discovery during status refreshes. It only fills records
/// that were left ambiguous at spawn, and never overwrites an existing id.
pub fn adopt_prime_identities(
    root: &Path,
    cfg: &Config,
    workers: &mut [Worker],
    snapshots: &std::collections::HashMap<String, std::sync::Arc<crate::prime::Snapshot>>,
) {
    // Build the claimed set from the slice already in hand; a fresh
    // `registry::list` here would re-read the store on every 2s tick.
    let mut claimed = std::collections::HashSet::new();
    for worker in workers.iter() {
        if let Some(id) = &worker.prime_session_id {
            claimed.insert(id.to_string());
        }
        if let Some(file) = &worker.prime_session_file {
            claimed.insert(file.to_string_lossy().to_string());
        }
    }
    for worker in workers.iter_mut() {
        if !is_prime_harness(&worker.harness) {
            continue;
        }
        // Each alias can point at a different daemon. Adopting an id from
        // another installation roster would attach the wrong transcript.
        let Some(snapshot) = snapshots.get(&*worker.harness) else {
            continue;
        };
        if worker.prime_session_id.is_some() {
            continue;
        }
        // Keep the current record out of the claimed set: it has no identity
        // yet, but a stale file from an older failed attempt may still exist.
        if let Some(existing) = &worker.prime_session_file {
            claimed.remove(&existing.to_string_lossy().to_string());
        }
        if let crate::prime::Discovery::Found {
            session_id,
            session_file,
        } = snapshot.discover(worker, worker.updated, &claimed)
        {
            // Read-modify-write under the registry lock. Saving the stale
            // slice entry could resurrect a record removed by kill --forget or
            // overwrite a concurrent status/task update.
            let _lock = match crate::registry::lock(root) {
                Ok(lock) => lock,
                Err(_) => continue,
            };
            let Ok(Some(mut current)) = crate::registry::find(root, &worker.name) else {
                continue;
            };
            // Another refresh may have adopted an identity while this one was
            // deciding; never overwrite a durable identity.
            if current.prime_session_id.is_some() {
                worker.prime_session_file = current.prime_session_file.clone();
                worker.prime_session_id = current.prime_session_id.clone();
                continue;
            }
            current.prime_session_file = Some(session_file.clone().into());
            current.prime_session_id = Some(session_id.clone().into());
            if crate::registry::save(root, &current).is_err() {
                continue;
            }
            worker.prime_session_file = Some(session_file.clone().into());
            worker.prime_session_id = Some(session_id.clone().into());
            claimed.insert(session_id);
            claimed.insert(session_file.to_string_lossy().to_string());
        }
    }
    let _ = cfg;
}
