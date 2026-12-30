use super::lock::{lock, workers_dir};
use super::record::Worker;
use super::record_io::read_worker;
use super::snapshot::list;
use super::write::to_json;
use crate::util::file_stem;
use crate::util::{atomic_write, display_safe};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub(crate) fn find(root: &Path, name: &str) -> Result<Option<Worker>, String> {
    Ok(find_with_listing(root, name)?.0)
}

/// Like [`find`], but on a miss also returns the listing it built, so a caller
/// that needs the full set (for a hint) reuses it instead of parsing the
/// registry a second time. The listing is `None` on the fast direct-read hit.
pub(crate) fn find_with_listing(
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

/// Whether the record file of `stem` is on disk in `dir` (`workers_dir`).
///
/// A listing leaves out a record that did not parse, and one written after it
/// was built, so "not listed" does not prove "forgotten". Code that is about to
/// delete a worker's data asks this first. Any error but "not found" is a yes.
pub(crate) fn may_have_record(dir: &Path, stem: &str) -> bool {
    !matches!(
        fs::symlink_metadata(dir.join(format!("{stem}.json"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

/// RG-04: where a record for `name` must be written so a rewrite can
/// never fork it. The canonical path wins when it already holds this
/// worker — it is also the copy the listing ranks first. When it does
/// not, the record may live at its real legacy/renamed path (found by
/// content, the way `remove` and the status merge resolve it): writing
/// the canonical path then would create a second copy, and the listing
/// would resurrect whichever copy ranked higher on a later pass. Only a
/// name with no file anywhere gets the canonical path.
///
/// Resolving by content costs a scan, so the scan result is memoised per
/// root in `DIR_INDEX`, keyed to the identity stamp of the workers
/// directory: a create/delete/rename changes the stamp and forces one
/// rebuild, while a content rewrite (which cannot move a record) leaves
/// the index valid. `save` refreshes the stamp after every write, so a
/// bulk creation costs one scan total instead of one per record.
fn save_path(root: &Path, name: &str) -> PathBuf {
    let canonical = workers_dir(root).join(format!("{}.json", file_stem(name)));
    if read_worker(&canonical).is_ok_and(|live| &*live.name == name) {
        return canonical;
    }
    match indexed_record_path(root, name) {
        Some(path) => path,
        None => canonical,
    }
}

/// Identity stamp of one record directory: inode, length and mtime, or
/// zeroes when the directory does not exist.
fn dir_stamp(dir: &Path) -> (u64, u64, SystemTime) {
    match fs::metadata(dir) {
        Ok(meta) => (
            meta.ino(),
            meta.len(),
            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        ),
        Err(_) => (0, 0, SystemTime::UNIX_EPOCH),
    }
}

fn dirs_stamp(root: &Path) -> (u64, u64, SystemTime) {
    dir_stamp(&workers_dir(root))
}

struct DirIndex {
    stamp: (u64, u64, SystemTime),
    paths: HashMap<String, PathBuf>,
}

thread_local! {
    static DIR_INDEX: RefCell<HashMap<PathBuf, DirIndex>> = RefCell::new(HashMap::new());
}

/// The indexed real path of `name` under `root`, building the index by
/// one content scan when the directory stamp moved since the last build.
fn indexed_record_path(root: &Path, name: &str) -> Option<PathBuf> {
    let stamp = dirs_stamp(root);
    DIR_INDEX.with(|index| {
        let mut index = index.borrow_mut();
        let stale = index.get(root).is_none_or(|entry| entry.stamp != stamp);
        if stale {
            let paths = match record_paths(root) {
                Ok(found) => found.into_iter().fold(HashMap::new(), |mut map, (n, p)| {
                    map.entry(n).or_insert(p);
                    map
                }),
                Err(_) => HashMap::new(),
            };
            index.insert(
                root.to_path_buf(),
                DirIndex {
                    stamp: dirs_stamp(root),
                    paths,
                },
            );
        }
        index
            .get(root)
            .and_then(|entry| entry.paths.get(name).cloned())
    })
}

/// Record a write in the index and refresh its stamp, so the next save in this
/// process resolves from memory instead of re-scanning.
///
/// Only an index that was actually *built* is updated. Creating an empty one
/// here was a fork: the entry carries a stamp taken after the write but no map,
/// and `indexed_record_path` trusts a current stamp, so every later lookup
/// answered "no file for this name" — and `save_path` fell back to the
/// canonical path for a worker whose real record is legacy or renamed, writing
/// the second copy RG-04 exists to prevent. Without an entry, the next lookup
/// sees a miss and scans. Best-effort: a failed write leaves the index for that
/// scan to rebuild.
fn index_write(root: &Path, name: &str, path: &Path) {
    DIR_INDEX.with(|index| {
        let mut index = index.borrow_mut();
        let Some(entry) = index.get_mut(root) else {
            return;
        };
        entry.paths.insert(name.to_string(), path.to_path_buf());
        entry.stamp = dirs_stamp(root);
    });
}

pub(crate) fn save(root: &Path, worker: &Worker) -> Result<(), String> {
    let _lock = lock(root)?;
    match write_record(root, worker)?.filter(|p| p.same_incarnation(worker)) {
        Some(prev) => {
            if prev.status != worker.status {
                super::events::record_transition(root, worker, &prev.status, None);
            }
        }
        None => super::events::record_transition(root, worker, "", None),
    }
    Ok(())
}

/// Record new workers together: all of them or none, with one append to the
/// event log. The caller holds [`lock`] since it checked their names.
pub(crate) fn save_new(root: &Path, workers: &[&Worker]) -> Result<(), String> {
    let _lock = lock(root)?;
    for (written, worker) in workers.iter().enumerate() {
        let Err(mut error) = write_record(root, worker) else {
            continue;
        };
        for undo in &workers[..written] {
            if let Err(e) = remove_if_identity(root, undo) {
                error = format!(
                    "{error}; the record of `{}` was left behind: {e}",
                    display_safe(&undo.name, false)
                );
            }
        }
        return Err(error);
    }
    super::events::record_spawned(root, workers);
    Ok(())
}

/// Write the record and nothing else. Returns the one it replaced.
fn write_record(root: &Path, worker: &Worker) -> Result<Option<Worker>, String> {
    // This lock covers the write only, not the read-modify-write around it:
    // two callers that each `find` a record, mutate their own snapshot and
    // `save` it back can still clobber each other (a concurrent kill lost to a
    // stale error/denied write). A caller that read-checks-writes must hold
    // [`lock`] across the `find`+`save`, or use [`update`], which does.
    // `lock` already runs `ensure_state`, which creates the record directories
    // and keeps the state directory hygienic: calling it a second time made
    // every save pay for the same `ensure_dir` twice.
    let _lock = lock(root)?;
    // RG-04: a legacy/renamed record is rewritten at its real path, not
    // forked onto the canonical one (see `save_path`).
    let path = save_path(root, &worker.name);
    let previous = read_worker(&path).ok();
    let text = to_json(worker);
    atomic_write(&path, &text).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    index_write(root, &worker.name, &path);
    Ok(previous)
}

/// Write `replacement` only when the record on disk is still the
/// incarnation `expected` describes, under the lock.
///
/// Identity is session + created + incarnation token
/// ([`Worker::same_incarnation`]) — so a kill followed by a respawn
/// under the same name in the same second (same `created`, same
/// deterministic session, new token) is never overwritten by a stale
/// snapshot, while a status-only change to the same incarnation does
/// not block the write. Returns `Ok(false)` when the record is gone
/// or belongs to a different incarnation. The two records must carry
/// the same name; a mismatch is a caller bug and is reported, not
/// written.
pub(crate) fn save_if_identity(
    root: &Path,
    expected: &Worker,
    replacement: &Worker,
) -> Result<bool, String> {
    replace_with(root, expected, replacement, save)
}

/// [`save_if_identity`] without an event: for a launch whose outcome is not
/// known yet, and for a rollback, which puts back a status the log already has.
/// The caller records what the log has to learn.
pub(crate) fn replace_quietly(
    root: &Path,
    expected: &Worker,
    replacement: &Worker,
) -> Result<bool, String> {
    replace_with(root, expected, replacement, |root, worker| {
        write_record(root, worker).map(|_| ())
    })
}

fn replace_with(
    root: &Path,
    expected: &Worker,
    replacement: &Worker,
    write: impl FnOnce(&Path, &Worker) -> Result<(), String>,
) -> Result<bool, String> {
    if replacement.name != expected.name {
        return Err(format!(
            "cannot save {} over {}: record names differ",
            display_safe(&replacement.name, false),
            display_safe(&expected.name, false)
        ));
    }
    let _lock = lock(root)?;
    let Some(live) = find(root, &expected.name)? else {
        return Ok(false);
    };
    if !live.same_incarnation(expected) {
        return Ok(false);
    }
    write(root, replacement)?;
    Ok(true)
}

/// Remove the record named by `expected` only when it is still that
/// incarnation (session + created + incarnation token), under the lock.
///
/// The launch-failure path in `worker::spawn` removes the record it
/// just wrote; between that write and the failure a concurrent
/// forget + respawn may have put a *new* worker under the same name, and
/// the blind [`remove`] would delete the new record. Returns `Ok(true)`
/// when a record was removed, `Ok(false)` when there was nothing (left)
/// of this incarnation to remove.
pub(crate) fn remove_if_identity(root: &Path, expected: &Worker) -> Result<bool, String> {
    let _lock = lock(root)?;
    let Some(live) = find(root, &expected.name)? else {
        return Ok(false);
    };
    if !live.same_incarnation(expected) {
        return Ok(false);
    }
    remove(root, &expected.name)?;
    Ok(true)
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
/// (session + created + incarnation token, via `Worker::same_incarnation`) is matched
/// against the live record for that check.
pub(crate) fn update<F>(root: &Path, snapshot: &Worker, f: F) -> Result<Option<Worker>, String>
where
    F: FnOnce(&mut Worker) -> bool,
{
    let _lock = lock(root)?;
    let Some(mut live) = find(root, &snapshot.name)? else {
        return Ok(None);
    };
    if !live.same_incarnation(snapshot) {
        return Ok(None);
    }
    if !f(&mut live) {
        return Ok(None);
    }
    // Persist through the conditional write: the identity is re-checked
    // under this same lock, so the write below cannot land on a record
    // that stopped being `snapshot`'s incarnation after the re-read.
    if !save_if_identity(root, snapshot, &live)? {
        return Ok(None);
    }
    Ok(Some(live))
}

/// Map each record's name to its real on-disk path, content-matching non-
/// canonical files the way [`remove`] does: a renamed record whose file
/// name is not `file_stem(name)` still resolves. The status merge needs
/// this because it otherwise rebuilds a canonical path that does not exist
/// for those records and silently drops their report. A read error is
/// fatal (matching [`list`](super::list)).
pub(crate) fn record_paths(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    let dir = workers_dir(root);
    if !dir.exists() {
        return Ok(out);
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
        if let Ok(w) = read_worker(&path) {
            out.push((w.name.to_string(), path));
        }
    }
    Ok(out)
}

/// Whether `stem` is the derived file name of the worker name it spells out. A
/// name that `file_stem` had to shorten or rewrite cannot be told this way.
fn is_derived_stem(stem: &str) -> bool {
    stem.rsplit_once('-')
        .is_some_and(|(name, _)| file_stem(name) == stem)
}

pub(crate) fn remove(root: &Path, name: &str) -> Result<(), String> {
    // Take the same advisory lock `save` does: a concurrent spawn or status
    // merge writes through this lock, so removing without it could race a
    // write that recreates the record we just deleted.
    let _lock = lock(root)?;
    let stem = file_stem(name);
    // Match by content, not only by the derived filename. Renamed state files
    // and records written by older versions must still be removable, and a copy
    // of the same record under another name must not survive the forget,
    // whatever order the directory returns its entries in. Only a file that has
    // the derived name of another worker is not read, or forgetting a batch
    // would parse the whole registry once per record. When this worker has no
    // file of its own, every other one is read.
    let dir = workers_dir(root);
    if dir.exists() {
        let has_own_file = may_have_record(&dir, &stem);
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
                .is_some_and(|s| s == stem);
            if stem_matches {
                fs::remove_file(&path).map_err(|e| {
                    format!(
                        "cannot remove {}: {}",
                        display_safe(&path.display().to_string(), false),
                        display_safe(&e.to_string(), false)
                    )
                })?;
                continue;
            }
            let of_another = has_own_file
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(is_derived_stem);
            if !of_another && read_worker(&path).is_ok_and(|a| &*a.name == name) {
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

#[cfg(test)]
mod tests {
    use super::{file_stem, is_derived_stem, list, save_new, workers_dir};

    #[test]
    fn a_group_that_cannot_be_recorded_leaves_no_record() {
        let root = crate::util::TempRoot::new("save-new");
        let [a, b, c] = ["a", "b", "c"].map(|name| super::super::sample(name, 1));
        // A record cannot replace a directory.
        let blocked = workers_dir(&root).join(format!("{}.json", file_stem("c")));
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(save_new(&root, &[&a, &b, &c]).is_err());
        std::fs::remove_dir(&blocked).unwrap();
        assert!(list(&root).unwrap().is_empty());
        let seq = || super::super::events::end_of_log(&root).seq;
        assert_eq!(seq(), 0);
        save_new(&root, &[&a, &b, &c]).unwrap();
        assert_eq!((list(&root).unwrap().len(), seq()), (3, 3));
    }

    #[test]
    fn only_a_derived_file_name_vouches_for_its_record() {
        assert!(is_derived_stem(&file_stem("auth")));
        assert!(is_derived_stem(&file_stem("p2-codex")));
        // Rewritten or shortened by the slug: the name cannot be read back.
        assert!(!is_derived_stem(&file_stem("copy target")));
        assert!(!is_derived_stem(&file_stem(&"long".repeat(20))));
        assert!(!is_derived_stem("renamed-copy"));
        assert!(!is_derived_stem(&format!("{}-copy", file_stem("auth"))));
        assert!(!is_derived_stem("legacy"));
    }
}
