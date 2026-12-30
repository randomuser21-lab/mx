use super::lock::workers_dir;
use super::record::Worker;
use super::record_io::read_worker;
use super::tree::tree_order;
use crate::util::display_safe;
use crate::util::file_stem;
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
    /// RG-06: the file's inode. mtime+len alone cannot tell a replaced
    /// record from an untouched one when a rewrite lands in the same
    /// nanosecond with the same length (temp+rename always swaps the
    /// inode); the inode makes the stamp an identity, not a hint.
    /// Zero on platforms that do not report one.
    inode: u64,
}

fn record_stamp(meta: &fs::Metadata) -> RecordStamp {
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt as _;
        meta.ino()
    };
    #[cfg(not(unix))]
    let inode = 0;
    RecordStamp {
        modified: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)),
        len: meta.len(),
        inode,
    }
}

// RG-06/05 watch-points: which roots this thread has listed (id + index
// into the memo key) and which corrupt-record stamps it has already
// warned about. Both are thread-local like the memo itself: the
// dashboard's refresh thread is the long-lived reader.
thread_local! {
    static ROOT_IDS: RefCell<HashMap<std::path::PathBuf, u32>> = RefCell::new(HashMap::new());
    static CORRUPT_WARNED: RefCell<HashMap<std::path::PathBuf, RecordStamp>> =
        RefCell::new(HashMap::new());
    #[cfg(test)]
    static CORRUPT_WARNINGS: Cell<u64> = const { Cell::new(0) };
    /// How many record files this thread's passes have parsed.
    #[cfg(test)]
    pub(crate) static PARSES: Cell<u64> = const { Cell::new(0) };
}

/// The stable per-thread id of one registry root, assigned on first sight.
/// The memo key carries it (RG-06): keying only by directory rank + file
/// name let two projects whose record files share a name, length, mtime
/// and inode collide in one memo. The id is only ever compared for
/// equality within this thread, so a sequential assignment is the whole
/// hash the key needs.
fn root_id(root: &Path) -> u32 {
    ROOT_IDS.with(|ids| {
        let mut ids = ids.borrow_mut();
        let next = ids.len() as u32;
        *ids.entry(root.to_path_buf()).or_insert(next)
    })
}

#[cfg(test)]
fn note_corrupt_warning() {
    CORRUPT_WARNINGS.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
fn note_corrupt_warning() {}

/// How many corrupt-record warnings this thread has emitted (test counter).
#[cfg(test)]
pub(crate) fn corrupt_warning_count() -> u64 {
    CORRUPT_WARNINGS.with(Cell::get)
}

/// Reset this thread's corrupt-warning counter and warned-stamp cache, so
/// a test measures only its own passes. No production caller: the cache
/// itself is the warn-once mechanism.
#[cfg(test)]
pub(crate) fn reset_corrupt_warning_count() {
    CORRUPT_WARNINGS.with(|count| count.set(0));
    CORRUPT_WARNED.with(|warned| warned.borrow_mut().clear());
}

/// RG-05: warn about one unreadable record file once per (path, stamp).
/// The listing passes every two seconds would otherwise re-warn about the
/// same corrupt file forever, growing `mx.log` with one line per pass;
/// a changed stamp (the file was rewritten) warns again, because that is
/// a new corruption, not the persistent condition already reported. The
/// cache is capped like the messages warn-once set: past the cap it
/// clears wholesale and a persistent repeat may warn one extra time.
fn warn_corrupt_once(path: &Path, stamp: RecordStamp) {
    let first = CORRUPT_WARNED.with(|warned| {
        let mut warned = warned.borrow_mut();
        if warned.len() >= 256 && !warned.contains_key(path) {
            warned.clear();
        }
        match warned.get(path) {
            Some(seen) if *seen == stamp => false,
            _ => {
                warned.insert(path.to_path_buf(), stamp);
                true
            }
        }
    });
    if first {
        note_corrupt_warning();
        crate::log::warning(
            "registry",
            &format!(
                "skipping unreadable record {}",
                display_safe(&path.display().to_string(), false)
            ),
        );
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
    /// That buys a steady-state pass that opens no record file: without it,
    /// every refresh reads and parses all of them.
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
    /// RG-06: which registry root this entry was parsed under (see
    /// `root_id`). A file name + directory rank is unique only inside one
    /// root; without this the memo could move a record across projects.
    root: u32,
    /// Directory rank; always 0 now that only `workers/` exists.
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
    /// The generation (`PASS_GEN`) of the first pass that saw this `stamp`. A
    /// record may only be reused when the caller's list was produced by a pass
    /// at least this recent: an older list holds what the file said before, and
    /// moving that across would make a status that never changed on disk
    /// oscillate forever. Reading the same content again does not move it: the
    /// dashboard's list is always a pass old, so nothing would ever be reused.
    parsed: u32,
    seen: u32,
}

impl Remembered {
    /// Order within the memo: root, then directory, then file name.
    fn key(&self) -> (u32, u8, &str) {
        (self.root, self.dir, &self.file)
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
    /// A copy of each record whose file was new or changed in the last pass, by
    /// root and file name. The dashboard still draws that pass's list during
    /// the next one and hands back the list before it, so without the copy
    /// every change would be parsed twice.
    recent: HashMap<(u32, Box<str>), Worker>,
}

impl Memo {
    fn find(&self, root: u32, dir: u8, file: &str) -> Option<usize> {
        self.entries
            .binary_search_by(|e| e.key().cmp(&(root, dir, file)))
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
    Ok(scan(root, None, false)?.workers)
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
    scan(root, previous, true)
}

/// `keep_copies` is for a caller that comes back: see [`Memo::recent`].
fn scan(root: &Path, previous: Option<Listing>, keep_copies: bool) -> Result<Listing, String> {
    // A list older than the content of a file is not a reuse candidate for it:
    // only a record that has not changed since the caller's list was made can
    // be moved across.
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
    let root_id = root_id(root);
    let pass = PASS_GEN.with(|p| {
        let next = p.get().wrapping_add(1);
        p.set(next);
        next
    });
    let mut finder = SlotFinder {
        root: root_id,
        pass,
        previous_pass,
        keep_copies,
        reuse,
        frozen,
        parsed_new: Vec::new(),
        recent: RECORD_STAMPS.with(|memo| std::mem::take(&mut memo.borrow_mut().recent)),
    };
    let dirs = [workers_dir(root)];
    // Deterministic precedence: the canonical filename wins, then the most
    // recently updated copy. Ranked records are deduplicated by name below,
    // which keeps the previous copy of a name only when the copy just ranked
    // higher.
    let mut ranked: Vec<(Rank, usize)> = Vec::new();
    let mut ranked_slots: HashSet<usize> = HashSet::new();
    let mut duplicate_slot = false;
    for (index, dir) in dirs.iter().enumerate() {
        if !dir.exists() {
            continue;
        }
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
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
            let Some((at, canonical)) = finder.slot_of(&entry.path(), index as u8) else {
                continue;
            };
            // Two files for one name (a renamed copy, or the fork RG-04
            // prevents) both rank onto the *same* slot through the reuse
            // key, so `ranked.len() == total` no longer proves every slot's file
            // is still on disk: it can hide a slot whose file was deleted
            // behind a duplicate that pushed a second rank. The steady path
            // below emits every slot unchecked, so a duplicate has to send the
            // pass down the general path, which drops the vanished one.
            if !ranked_slots.insert(at) {
                duplicate_slot = true;
            }
            let updated = if at < frozen {
                slots[at].as_ref().expect("a filled slot").updated
            } else {
                finder.parsed_new[at - frozen].updated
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
    let parsed_new = finder.parsed_new;
    slots.extend(parsed_new.into_iter().map(Some));
    let total = slots.len();
    // Steady state: every slot is still on disk (`ranked.len() == total`) and
    // nothing was parsed this pass (`total == frozen`, since `parsed_new` was
    // just extended in). The previous list is already deduplicated, so its
    // unique-name slots are the output order as-is: move the records straight
    // out instead of materialising a `0..total` index vec and walking it a
    // second time on every 2 s refresh. A vanished file or a parsed record
    // falls through to the general path, which is also what a duplicate name
    // needs.
    let steady = total == frozen && ranked.len() == total && !duplicate_slot;
    let mut workers: Vec<Worker> = if steady {
        slots
            .into_iter()
            .map(|slot| slot.expect("a filled slot"))
            .collect()
    } else {
        best_of_each_name(slots, &ranked)
    };
    // A steady pass cannot have changed a name, a parent or a record's
    // presence, and the list it moved across was already tree-ordered, so the
    // walk would return the identity permutation. Skipping it saves six
    // O(n) allocations per pass on a registry that is not moving, which on a
    // 2000-record project is the difference between a pass that allocates and
    // one that does not.
    if !steady {
        sort_as_tree(&mut workers);
    }
    Ok(Listing {
        pass,
        steady,
        workers,
    })
}

/// Which copy of a record wins: directory, canonical file name, `updated`.
type Rank = (u8, u8, u64);

/// Finds the slot of each record file: the previous list's slots, then
/// `parsed_new` past them.
struct SlotFinder<'a> {
    root: u32,
    pass: u32,
    /// The pass that made the previous list.
    previous_pass: u32,
    keep_copies: bool,
    /// Record name -> its slot in the previous list.
    reuse: HashMap<&'a str, usize>,
    /// How many slots the previous list has.
    frozen: usize,
    parsed_new: Vec<Worker>,
    /// Taken out of the memo: see [`Memo::recent`].
    recent: HashMap<(u32, Box<str>), Worker>,
}

impl SlotFinder<'_> {
    /// The slot of the record in `path`, and whether the file has the record's
    /// canonical name; `None` when the file is not a readable record.
    fn slot_of(&mut self, path: &Path, disk: u8) -> Option<(usize, bool)> {
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            return None;
        }
        let file = path.file_name().and_then(|n| n.to_str())?;
        // A symlink (or any other non-regular file) is not a record:
        // `read_worker` refuses one, so skip it here rather than warn once
        // per pass forever. The stamp comes from `symlink_metadata` for the
        // same reason: a stamp taken through the link would be memoised for
        // a file that never parses, and the entry would be dropped again on
        // the next pass.
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        let stamp = record_stamp(&meta);
        // A record whose stamp is unchanged still parses to what the last
        // pass got, so move that record across instead of reading and
        // decoding it again. Only a changed file costs a parse.
        let mut found: Option<usize> = None;
        let mut canonical = false;
        // The pass that first saw this content, when an earlier one did.
        let mut known_since: Option<u32> = None;
        RECORD_STAMPS.with(|memo| {
            let mut memo = memo.borrow_mut();
            let Some(at) = memo.find(self.root, disk, file) else {
                return;
            };
            let entry = &mut memo.entries[at];
            // Still here this pass: it must not be dropped as stale.
            entry.seen = self.pass;
            canonical = entry.canonical;
            if entry.stamp == stamp && stamp.modified != 0 {
                known_since = Some(entry.parsed);
                if self.previous_pass >= entry.parsed {
                    found = self.reuse.get(&*entry.name).copied();
                }
            }
        });
        // The record is unchanged and the caller still holds it: its slot
        // is taken after the scan, not here, so the reuse key keeps
        // pointing at a filled slot.
        if let Some(at) = found {
            return Some((at, canonical));
        }
        if known_since.is_some() && !self.recent.is_empty() {
            if let Some(copy) = self.recent.remove(&(self.root, file.into())) {
                return Some((self.push(copy), canonical));
            }
        }
        self.parse(path, file, disk, stamp, known_since)
    }

    /// Read the record in `path` and memoise what it said.
    fn parse(
        &mut self,
        path: &Path,
        file: &str,
        disk: u8,
        stamp: RecordStamp,
        known_since: Option<u32>,
    ) -> Option<(usize, bool)> {
        #[cfg(test)]
        PARSES.with(|count| count.set(count.get() + 1));
        let Ok(parsed) = read_worker(path) else {
            // A file that will not parse has nothing worth memoising,
            // and a changed file has already had its entry overwritten
            // in place below. Skip it, but say so: a corrupt, oversized
            // or non-regular record silently vanishing from the
            // registry is otherwise impossible to diagnose.
            // RG-05: once per (path, stamp) — the same corrupt
            // file must not warn on every 2 s pass.
            warn_corrupt_once(path, stamp);
            RECORD_STAMPS.with(|memo| {
                let mut memo = memo.borrow_mut();
                if let Some(at) = memo.find(self.root, disk, file) {
                    memo.entries.remove(at);
                }
            });
            return None;
        };
        let canonical = file.strip_suffix(".json") == Some(&*file_stem(&parsed.name));
        let fresh = Remembered {
            root: self.root,
            dir: disk,
            file: file.into(),
            stamp,
            name: parsed.name.clone(),
            canonical,
            parsed: known_since.unwrap_or(self.pass),
            seen: self.pass,
        };
        RECORD_STAMPS.with(|memo| {
            let mut memo = memo.borrow_mut();
            if self.keep_copies && known_since.is_none() {
                memo.recent.insert((self.root, file.into()), parsed.clone());
            }
            match memo.find(self.root, disk, file) {
                // The key did not move, so overwriting in place keeps
                // the table sorted.
                Some(at) => memo.entries[at] = fresh,
                None => memo.fresh.push(fresh),
            }
        });
        Some((self.push(parsed), canonical))
    }

    /// Past the frozen prefix: the scan never searches it.
    fn push(&mut self, worker: Worker) -> usize {
        self.parsed_new.push(worker);
        self.frozen + self.parsed_new.len() - 1
    }
}

/// One record per name, kept at its best-ranked slot. The order of `slots`
/// is the output order, so the first slot of a name that carries the best
/// rank is the one emitted; names are compared through a map, never
/// sorted.
fn best_of_each_name(mut slots: Vec<Option<Worker>>, ranked: &[(Rank, usize)]) -> Vec<Worker> {
    // Rank of each slot, or `None` for a previous slot
    // whose file is gone this pass (it must not be emitted). Every file the
    // scan saw was pushed to `ranked` exactly once, so this is a fill.
    let mut rank_of: Vec<Option<Rank>> = vec![None; slots.len()];
    for (rank, at) in ranked {
        rank_of[*at] = Some(*rank);
    }
    let name_of: Vec<&str> = slots
        .iter()
        .map(|s| &*s.as_ref().expect("a filled slot").name)
        .collect();
    let mut best: HashMap<&str, Rank> = HashMap::with_capacity(name_of.len());
    for at in 0..slots.len() {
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
    for at in 0..slots.len() {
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
}

/// `list` consumes this order; tree order keeps children
/// next to their parent in the dashboard.
fn sort_as_tree(workers: &mut [Worker]) {
    let order = tree_order(workers);
    if order.len() != workers.len() {
        return;
    }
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
