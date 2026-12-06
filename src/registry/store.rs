use super::lock::{ensure_state, legacy_agents_dir, lock, workers_dir};
use super::record::Worker;
use super::record_io::{file_stem, read_worker};
use super::snapshot::list;
use super::write::to_json;
use crate::util::{atomic_write, display_safe};
use std::fs;
use std::path::Path;

pub fn find(root: &Path, name: &str) -> Result<Option<Worker>, String> {
    Ok(find_with_listing(root, name)?.0)
}

/// Like [`find`], but on a miss also returns the listing it built, so a caller
/// that needs the full set (for a hint) reuses it instead of parsing the
/// registry a second time. The listing is `None` on the fast direct-read hit.
pub fn find_with_listing(
    root: &Path,
    name: &str,
) -> Result<(Option<Worker>, Option<Vec<Worker>>), String> {
    // The filename is deterministic, so the common case is one open instead of
    // parsing the whole registry. Fall back to a scan for renamed files.
    let direct = workers_dir(root).join(format!("{}.json", file_stem(name)));
    if let Ok(worker) = read_worker(&direct) {
        if &*worker.name == name {
            return Ok((Some(worker), None));
        }
    }
    let known = list(root)?;
    let found = known.iter().find(|a| &*a.name == name).cloned();
    Ok((found, Some(known)))
}

pub fn save(root: &Path, worker: &Worker) -> Result<(), String> {
    // This lock covers the write only, not the read-modify-write around it:
    // two callers that each `find` a record, mutate their own snapshot and
    // `save` it back can still clobber each other (a concurrent kill lost to a
    // stale error/denied write). A caller that read-checks-writes must hold
    // [`lock`] across the `find`+`save`, or use [`update`], which does.
    let _lock = lock(root)?;
    ensure_state(root)?;
    let path = workers_dir(root).join(format!("{}.json", file_stem(&worker.name)));
    let text = to_json(worker);
    atomic_write(&path, &text).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })
}

/// Locked read-modify-write of one record, by name.
///
/// Takes the advisory lock, re-reads the live record (so a concurrent
/// `kill --forget`, respawn or status change is seen, not clobbered), and only
/// then applies `f`. `f` returns `true` to persist the mutated record, `false`
/// to leave it untouched. The fresh record is saved under the same lock.
///
/// Returns `Ok(Some(record))` with the persisted record, `Ok(None)` when the
/// record is gone (a concurrent forget removed it — never recreated from a
/// stale snapshot) or now belongs to a different worker (killed and respawned
/// under the same name), or when `f` declined to write. The snapshot identity
/// (`created` + `session`) is matched against the live record for that check.
pub fn update<F>(root: &Path, snapshot: &Worker, f: F) -> Result<Option<Worker>, String>
where
    F: FnOnce(&mut Worker) -> bool,
{
    let _lock = lock(root)?;
    let Some(mut live) = find(root, &snapshot.name)? else {
        return Ok(None);
    };
    if live.created != snapshot.created || live.session != snapshot.session {
        return Ok(None);
    }
    if !f(&mut live) {
        return Ok(None);
    }
    save(root, &live)?;
    Ok(Some(live))
}

pub fn remove(root: &Path, name: &str) -> Result<(), String> {
    // Take the same advisory lock `save` does: a concurrent spawn or status
    // merge writes through this lock, so removing without it could race a
    // write that recreates the record we just deleted.
    let _lock = lock(root)?;
    let stem = file_stem(name);
    // The canonical record lives at workers_dir/<stem>.json. While it exists it
    // is the record, so a file under any other name is a shadowed copy we need
    // not parse to find: skip the content scan. The check is redone after every
    // removal, because the canonical file may be the one just deleted and a
    // copy of the same record under another name must not survive the forget.
    let direct = workers_dir(root).join(format!("{}.json", stem));
    let mut direct_exists = direct.exists();
    // Match by content, not only by the derived filename. Renamed state files
    // and records written by older versions must still be removable.
    for dir in [workers_dir(root), legacy_agents_dir(root)] {
        if !dir.exists() {
            continue;
        }
        let entries = fs::read_dir(&dir).map_err(|e| {
            format!(
                "cannot read {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            // The derived filename is the common case: remove on the name
            // alone and never pay for a parse.
            let stem_matches = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s == stem)
                .unwrap_or(false);
            if stem_matches {
                fs::remove_file(&path).map_err(|e| {
                    format!(
                        "cannot remove {}: {}",
                        display_safe(&path.display().to_string(), false),
                        display_safe(&e.to_string(), false)
                    )
                })?;
                // The canonical record may be the file just removed.
                direct_exists = direct.exists();
                continue;
            }
            // A non-matching name is only worth a content parse when no
            // canonical record already shadows it; otherwise the file is not
            // the record we are removing.
            if direct_exists {
                continue;
            }
            if read_worker(&path)
                .map(|a| &*a.name == name)
                .unwrap_or(false)
            {
                fs::remove_file(&path).map_err(|e| {
                    format!(
                        "cannot remove {}: {}",
                        display_safe(&path.display().to_string(), false),
                        display_safe(&e.to_string(), false)
                    )
                })?;
            }
        }
    }
    Ok(())
}