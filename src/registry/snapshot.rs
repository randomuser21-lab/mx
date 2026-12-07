use super::lock::{legacy_agents_dir, workers_dir};
use super::record::Worker;
use super::record_io::{file_stem, read_worker};
use super::tree::tree_order;
use crate::util::display_safe;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

/// A record's identity on disk. An untouched record is never re-read: the
/// dashboard lists the registry every two seconds, and re-opening and
/// re-parsing a thousand unchanged files was the largest idle cost a big
/// project paid (and the largest source of allocator churn).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct RecordStamp {
    /// Nanoseconds since the epoch, or 0 when the platform does not report
    /// it. Saturating at `u64::MAX` is 584 years of nanoseconds, and the memo
    /// holds one of these per record, so 16 bytes of `u128` (and the 16-byte
    /// alignment it forces on `Remembered`) bought nothing.
    modified: u64,
    len: u64,
}

fn record_stamp(meta: &fs::Metadata) -> RecordStamp {
    RecordStamp {
        modified: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)),
        len: meta.len(),
    }
}

thread_local! {
    /// What the last pass learned about each record file, keyed by directory
    /// and file name. Kept
    /// per thread because the dashboard's refresh thread is the only
    /// long-lived reader.
    ///
    /// The record's name lives here because a file's name is not its record's
    /// name: `file_stem` truncates and hashes it, and older versions used other
    /// schemes, so only a parse can tell which record a file holds. The
    /// `canonical` flag is memoised for the same reason: deciding it needs a
    /// `file_stem` of the record's name, which would otherwise be formatted
    /// and compared once per record per pass.
    ///
    /// The memo is retained memory, so it is kept as small as the job allows:
    /// a sorted `Vec` in place of a `HashMap` (no bucket array, and 16 bytes
    /// of key per record instead of a 24-byte `PathBuf` plus its own 60-odd
    /// byte heap string), keyed by the file name rather than the full path,
    /// which every entry in a directory shares. Measured on a 2000-record
    /// project it is 192 kB (96 bytes per record); the `HashMap` it replaced
    /// was 577 kB.
    ///
    /// That buys a steady-state pass that parses nothing: without it, the
    /// same project re-reads all 2000 files every refresh, which costs a
    /// hundred-odd milliseconds of CPU per pass.
    pub(crate) static RECORD_STAMPS: RefCell<Memo> = RefCell::new(Memo::default());
    /// Bumped once per pass. A record whose `seen` is behind is gone, and the
    /// memo drops it; that costs one integer per record instead of the
    /// `PathBuf` clone a "paths seen this pass" set would need.
    static PASS_GEN: Cell<u32> = const { Cell::new(0) };
}

/// One record file as the last pass left it.
///
/// The key is the file name plus which of the two record directories it sits
/// in, not the full path: every file in a directory shares the directory
/// prefix, so keying on the path pays for the same 60-odd bytes twice per
/// record, once in the key and once in its heap string.
pub(crate) struct Remembered {
    /// 0 for `workers/`, 1 for the legacy `agents/` directory. A file name is
    /// only unique within one directory, and the directory is a constant per
    /// file, so a byte is the whole rule.
    dir: u8,
    pub(crate) file: Box<str>,
    stamp: RecordStamp,
    /// The record's own name, which is not the file's: `file_stem` truncates
    /// and hashes it, and older versions used other schemes, so only a parse
    /// can tell which record a file holds. `canonical` is memoised for the
    /// same reason: it needs a `file_stem` of the record's name, which would
    /// otherwise be formatted and compared once per record per pass.
    ///
    /// Both live on the heap with no spare capacity: a `String` cloned out of
    /// a parsed record carries its capacity along.
    pub(crate) name: Box<str>,
    canonical: bool,
    /// The generation (`PASS_GEN`) of the pass that read and decoded this file.
    /// A record may only be reused when the caller's list was produced by a
    /// pass at least this recent: a list older than the parse would put the
    /// stale value back a pass later, and a status that never changed on disk
    /// would oscillate forever.
    parsed: u32,
    seen: u32,
}

impl Remembered {
    /// Order within the memo: directory, then file name.
    fn key(&self) -> (u8, &str) {
        (self.dir, &self.file)
    }
}

/// The memo: a key-sorted `Vec` plus the entries written during the current
/// pass, which are merged in once at the end.
///
/// Inserting into the sorted `Vec` as files are parsed would memmove the tail
/// once per record — on a 2000-record project that is the whole table, twice.
/// Collecting into `fresh` and sorting the result costs one pass over the
/// table per refresh that changed anything, and a plain append when nothing
/// did. Entries whose file changed are rewritten in place, which cannot
/// disturb the order because the key did not change.
#[derive(Default)]
pub(crate) struct Memo {
    pub(crate) entries: Vec<Remembered>,
    pub(crate) fresh: Vec<Remembered>,
}

impl Memo {
    fn find(&self, dir: u8, file: &str) -> Option<usize> {
        self.entries
            .binary_search_by(|e| e.key().cmp(&(dir, file)))
            .ok()
    }

    /// Keep only what this pass saw, then fold in the entries it parsed. The
    /// stale check runs first so a steady-state pass does no walk at all.
    fn finish(&mut self, pass: u32) {
        if self.entries.iter().any(|e| e.seen != pass) {
            self.entries.retain(|e| e.seen == pass);
        }
        if !self.fresh.is_empty() {
            // `append` empties the source but keeps its capacity: a second
            // table's worth of buckets for a vec that is about to be refilled
            // from zero. Drop it instead.
            let mut fresh = std::mem::take(&mut self.fresh);
            self.entries.append(&mut fresh);
            self.entries.sort_unstable_by(|a, b| a.key().cmp(&b.key()));
            // A pass that dropped records leaves the old table's capacity
            // behind; it is retained, so give the pages back once.
            if self.entries.capacity() > self.entries.len() * 2 {
                self.entries.shrink_to_fit();
            }
        }
    }
}

/// One pass over the registry, tagged with the generation that produced it.
///
/// The tag is what makes recycling correct: a caller may hand an old listing
/// back, and a record changed since that listing was parsed must be read again
/// rather than moved across as if its file had not moved.
#[derive(Clone)]
pub(crate) struct Listing {
    /// Generation (`PASS_GEN`) of the pass that produced this list.
    pub pass: u32,
    /// True when the pass moved every record across unchanged: nothing was
    /// parsed and nothing vanished. Anything derived from the list's content
    /// (the tree order, the resident-set trim) is still valid then, so a
    /// caller can skip recomputing it. A recycled list forged by a caller is
    /// `false`, which costs one recomputation rather than a stale answer.
    pub steady: bool,
    pub workers: Vec<Worker>,
}

pub(crate) fn list(root: &Path) -> Result<Vec<Worker>, String> {
    Ok(list_snapshot(root, None)?.workers)
}

/// List the registry, moving unchanged records out of `previous` instead of
/// re-reading and re-parsing them. The caller hands back the listing it has just
/// finished rendering, so a steady-state refresh allocates nothing for a
/// record nobody touched: it stats the file, finds the same stamp, and moves
/// the existing `Worker` into the new list.
///
/// `previous.pass` is part of the comparison, not just the stamps: the caller's
/// list may be older than the memo's parse of that file, and reusing it would
/// put a stale value back on screen a pass later. That bounce is what made a
/// status oscillate between two words without anything changing on disk.
pub(crate) fn list_snapshot(root: &Path, previous: Option<Listing>) -> Result<Listing, String> {
    // A list produced by an older pass than the memo's parse is not a reuse
    // candidate: only a record the memo parsed no later than the caller's last
    // pass can be moved across unchanged.
    let (previous_pass, previous_workers) = match previous {
        Some(listing) => (listing.pass, listing.workers),
        None => (0, Vec::new()),
    };
    // The previous list, kept in the order the caller holds it: the slots are
    // that order and hold the records, so an unchanged record is moved out by
    // slot instead of being read, decoded and allocated again. Records whose
    // file changed (or that the last pass never saw) are the only ones parsed.
    let mut slots: Vec<Option<Worker>> = previous_workers.into_iter().map(Some).collect();
    // Nothing is taken out of `slots` during the scan: the reuse key below
    // borrows the slots, and a record parsed this pass goes into `parsed_new`
    // past the frozen prefix instead of being pushed here. The previous list's
    // slots are the frozen prefix; the records move out only once the scan is
    // done, in the previous order followed by the new records.
    let frozen = slots.len();
    // Reuse key, built once: record name -> its slot in the previous order.
    // This replaces the name-sorted slots and their binary search, so the
    // previous list needs no ordering of its own.
    let reuse: HashMap<&str, usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, slot)| slot.as_ref().map(|w| (&*w.name, i)))
        .collect();
    let mut parsed_new: Vec<Option<Worker>> = Vec::new();
    let pass = PASS_GEN.with(|p| {
        let next = p.get().wrapping_add(1);
        p.set(next);
        next
    });
    let mut dirs = vec![workers_dir(root)];
    let legacy = legacy_agents_dir(root);
    if legacy.exists() {
        dirs.push(legacy);
    }
    // Deterministic precedence: a record in workers/ wins over the legacy
    // agents/ directory, then the canonical filename within that directory,
    // then the most recently updated copy. The directory rank must be part of
    // the key: `canonical` is relative to each directory, so a legacy record
    // stored under its canonical name used to tie with the workers/ copy.
    // Ranked records are deduplicated by name below, which keeps the previous
    // copy of a name only when the copy just ranked higher.
    let mut ranked: Vec<((u8, u8, u64), usize)> = Vec::new();
    for (index, dir) in dirs.iter().enumerate() {
        if !dir.exists() {
            continue;
        }
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            // A broken legacy directory must not hide a healthy registry.
            Err(_) if index > 0 => continue,
            Err(e) => {
                return Err(format!(
                    "cannot read {}: {}",
                    display_safe(&dir.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                ))
            }
        };
        let dir_rank = u8::from(index == 0);
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let (Some(file), Some(file_stem_text)) = (
                path.file_name().and_then(|n| n.to_str()),
                path.file_stem().and_then(|n| n.to_str()),
            ) else {
                continue;
            };
            let disk = index as u8;
            // A symlink (or any other non-regular file) is not a record:
            // `read_worker` refuses one, so skip it here rather than warn once
            // per pass forever. The stamp comes from `symlink_metadata` for the
            // same reason: a stamp taken through the link would be memoised for
            // a file that never parses, and the entry would be dropped again on
            // the next pass.
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            let stamp = record_stamp(&meta);
            // A record whose stamp is unchanged still parses to what the last
            // pass got, so move that record across instead of reading and
            // decoding it again. Only a changed file costs a parse.
            let mut found: Option<usize> = None;
            let mut canonical = false;
            RECORD_STAMPS.with(|memo| {
                let mut memo = memo.borrow_mut();
                let Some(at) = memo.find(disk, file) else {
                    return;
                };
                let entry = &mut memo.entries[at];
                // Still here this pass: it must not be dropped as stale.
                entry.seen = pass;
                canonical = entry.canonical;
                if entry.stamp == stamp && stamp.modified != 0 && previous_pass >= entry.parsed {
                    found = reuse.get(&*entry.name).copied();
                }
            });
            // The record is unchanged and the caller still holds it: its slot
            // is taken after the scan, not here, so the reuse key above keeps
            // pointing at a filled slot.
            let mut chosen = found;
            if chosen.is_none() {
                let Ok(parsed) = read_worker(&path) else {
                    // A file that will not parse has nothing worth memoising,
                    // and a changed file has already had its entry overwritten
                    // in place below. Skip it, but say so: a corrupt, oversized
                    // or non-regular record silently vanishing from the
                    // registry is otherwise impossible to diagnose.
                    crate::log::warning(
                        "registry",
                        &format!(
                            "skipping unreadable record {}",
                            display_safe(&path.display().to_string(), false)
                        ),
                    );
                    RECORD_STAMPS.with(|memo| {
                        let mut memo = memo.borrow_mut();
                        if let Some(at) = memo.find(disk, file) {
                            memo.entries.remove(at);
                        }
                    });
                    continue;
                };
                canonical = file_stem_text == file_stem(&parsed.name);
                let fresh = Remembered {
                    dir: disk,
                    file: file.into(),
                    stamp,
                    name: parsed.name.clone(),
                    canonical,
                    parsed: pass,
                    seen: pass,
                };
                RECORD_STAMPS.with(|memo| {
                    let mut memo = memo.borrow_mut();
                    match memo.find(disk, file) {
                        // The key did not move, so overwriting in place keeps
                        // the table sorted.
                        Some(at) => memo.entries[at] = fresh,
                        None => memo.fresh.push(fresh),
                    }
                });
                // Past the frozen prefix: the scan never searches it.
                chosen = Some(frozen + parsed_new.len());
                parsed_new.push(Some(parsed));
            }
            let at = chosen.expect("a record is either reused or just parsed");
            let updated = if at < frozen {
                slots[at].as_ref().expect("a filled slot").updated
            } else {
                parsed_new[at - frozen]
                    .as_ref()
                    .expect("a filled slot")
                    .updated
            };
            ranked.push(((dir_rank, u8::from(canonical), updated), at));
        }
    }
    // Forget the records that are gone, then merge in the ones this pass
    // parsed. Scanning for a stale entry first keeps a steady-state pass free
    // of both the retain walk and the merge.
    RECORD_STAMPS.with(|memo| memo.borrow_mut().finish(pass));
    // Append this pass's parsed records past the previous slots: the unified
    // index space is the previous order followed by the new records, so the
    // output order below is the previous order with new records appended and
    // no ordering of the records at all.
    slots.extend(parsed_new);
    let total = slots.len();
    // Steady state: every slot is still on disk (`ranked.len() == total`) and
    // nothing was parsed this pass (`total == frozen`, since `parsed_new` was
    // just extended in). The previous list is already deduplicated, so its
    // unique-name slots are the output order as-is: move the records straight
    // out instead of materialising a `0..total` index vec and walking it a
    // second time on every 2 s refresh. A vanished file or a parsed record
    // falls through to the general path, which is also what a duplicate name
    // needs.
    let steady = total == frozen && ranked.len() == total;
    let mut workers: Vec<Worker> = if steady {
        slots
            .into_iter()
            .map(|slot| slot.expect("a filled slot"))
            .collect()
    } else {
        // Rank of each slot in that index space, or `None` for a previous slot
        // whose file is gone this pass (it must not be emitted). Every file the
        // scan saw was pushed to `ranked` exactly once, so this is a fill.
        let mut rank_of: Vec<Option<(u8, u8, u64)>> = vec![None; total];
        for (rank, at) in &ranked {
            rank_of[*at] = Some(*rank);
        }
        // One record per name, kept at its best-ranked slot. The previous order
        // is the output order, so the first slot of a name that carries the best
        // rank is the one emitted; names are compared through a map, never
        // sorted. The block ends the shared borrows of `slots` before the
        // records move out.
        let name_of: Vec<&str> = slots
            .iter()
            .map(|s| &*s.as_ref().expect("a filled slot").name)
            .collect();
        let mut best: HashMap<&str, (u8, u8, u64)> = HashMap::with_capacity(name_of.len());
        for at in 0..total {
            if let Some(rank) = rank_of[at] {
                best.entry(name_of[at])
                    .and_modify(|b| {
                        if rank > *b {
                            *b = rank;
                        }
                    })
                    .or_insert(rank);
            }
        }
        let mut emitted: HashSet<&str> = HashSet::with_capacity(best.len());
        let mut order: Vec<usize> = Vec::with_capacity(best.len());
        for at in 0..total {
            if let Some(rank) = rank_of[at] {
                let name = name_of[at];
                if rank == best[name] && emitted.insert(name) {
                    order.push(at);
                }
            }
        }
        order
            .into_iter()
            .map(|at| slots[at].take().expect("a filled slot"))
            .collect()
    };
    // `list` consumes this order; tree order keeps children
    // next to their parent in the dashboard.
    //
    // A steady pass cannot have changed a name, a parent or a record's
    // presence, and the list it moved across was already tree-ordered, so the
    // walk below would return the identity permutation. Skipping it saves six
    // O(n) allocations per pass on a registry that is not moving, which on a
    // 2000-record project is the difference between a pass that allocates and
    // one that does not.
    if !steady {
        let order = tree_order(&workers);
        if order.len() == workers.len() {
            // Reorder in place by following cycles. Collecting into
            // `Vec<Option<Worker>>` first was a second copy of the registry alive
            // at the peak of a pass, next to the caller's own list: 2000 records
            // of 360 bytes is 703 kB of struct bytes that only existed to be
            // permuted. A permutation table of one `u32` per record does the same
            // reorder for 8 kB.
            let mut position: Vec<u32> = vec![0; workers.len()];
            for (destination, (source, _)) in order.iter().enumerate() {
                position[*source] = destination as u32;
            }
            for i in 0..workers.len() {
                while position[i] as usize != i {
                    let j = position[i] as usize;
                    workers.swap(i, j);
                    position.swap(i, j);
                }
            }
        }
    }
    Ok(Listing {
        pass,
        steady,
        workers,
    })
}
