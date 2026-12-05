use crate::util::{
    atomic_write, atomic_write_durable, display_safe, ensure_dir, now_secs, project_state_dir,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

/// A record's text fields are boxed strings rather than `String`s: the
/// dashboard keeps two of these lists alive between refreshes, so eight bytes
/// per field is 112 bytes per record, and at 2000 workers that is most of a
/// megabyte of resident memory for capacity nothing ever uses. A `Box<str>`
/// cannot be pushed into, which is the point: every mutation site builds a new
/// value instead of growing an allocation in place.
///
/// The fields whose value comes from a small closed set (`harness`, `status`,
/// `socket`, `model`) are `Arc<str>` instead, interned through
/// [`intern`]: 2000 records that all say `running` and `omp` hold one
/// allocation between them, not 2000. The saving is 0.32 MB at 1000 workers
/// and 0.64 MB at 2000, and it costs one atomic increment per clone.
#[derive(Clone, Debug)]
pub struct Worker {
    pub name: Box<str>,
    pub harness: Arc<str>,
    pub task: Box<str>,
    pub dir: Box<Path>,
    pub session: Box<str>,
    pub created: u64,
    pub updated: u64,
    pub status: Arc<str>,
    pub orchestrator: Box<str>,
    /// Name of the mx agent that spawned this one. Empty for agents started
    /// directly from the orchestrator session.
    pub parent: Box<str>,
    pub depth: usize,
    /// tmux socket the session lives on. Empty means the legacy shared server.
    pub socket: Arc<str>,
    /// Durable Prime Agent transcript. Together with `prime_session_id` this
    /// is the worker's Prime identity; both are absent for other harnesses.
    pub prime_session_file: Option<Box<Path>>,
    /// Durable Prime Agent session id (the transcript identity), never the
    /// ephemeral routing id used by the daemon.
    pub prime_session_id: Option<Box<str>>,
    /// mx tools this worker may use. `None` (key absent or null) means every
    /// tool, so records written before the policy existed keep working.
    pub mx_tools: Option<Vec<String>>,
    /// Slug of the shared objective this worker was spawned for. Empty means
    /// it answers to nobody but its parent. A slug, not a path: the text lives
    /// in `.mx/objectives/<slug>.md` and is read at spawn time.
    pub objective: Box<str>,
    /// Model pinned at spawn, empty for the harness default. Recorded so a
    /// restart rebuilds the same command line.
    pub model: Arc<str>,
    /// Liveness of the harness as of the last `refresh_statuses` pass.
    ///
    /// Presentation only: it is not part of the record (see `write_json`), so
    /// the on-disk bytes stay identical and `respawn_record`'s record compare
    /// is unaffected. A wedged harness keeps `status: "running"`; this is what
    /// tells the two apart.
    pub health: crate::worker::Health,
    /// Seconds since the pane last wrote, `None` when tmux reported no
    /// activity timestamp or this thread never refreshed.
    pub last_output_secs: Option<u64>,
    /// Consecutive turn-failure re-checks seen for the bounded retry, and the
    /// next time one is due (unix seconds). Runtime only, like `health`: not
    /// part of the record (`write_json`), so the on-disk bytes stay
    /// identical and a fresh dashboard gives a worker a fresh budget.
    pub turn_failures: u32,
    pub turn_retry_at: Option<u64>,
    /// Derived idle signal: a `running` worker whose activity clock has passed
    /// `general.idle_timeout_secs`. Presentation only, never persisted; it is
    /// recomputed on every `refresh_statuses` pass and makes `status_label`
    /// surface the worker as `waiting` so a stuck worker is visible.
    pub idle: bool,
}

/// Share one allocation for a value drawn from a small closed set.
///
/// The cache is process-wide and never evicted: its keys are the distinct
/// values of `harness`, `status`, `socket` and `model`, so it holds
/// a handful of short strings however many records are parsed. A poisoned lock
/// is taken as-is: the cache is a copy of data that still exists in every
/// record, so losing it costs memory, never correctness.
fn intern(text: &str) -> Arc<str> {
    static CACHE: LazyLock<Mutex<HashMap<Box<str>, Arc<str>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.get(text) {
        return existing.clone();
    }
    let value: Arc<str> = Arc::from(text);
    cache.insert(text.into(), value.clone());
    value
}

impl Worker {
    pub fn status_label(&self) -> &str {
        // A running worker that has been idle past the configured timeout is
        // surfaced as waiting without touching the persisted status.
        if self.idle && &*self.status == "running" {
            return "waiting";
        }
        match &*self.status {
            "pending" => "pending",
            "denied" => "denied",
            "running" => "running",
            "waiting" => "waiting",
            "done" => "done",
            "error" => "error",
            "paused" => "paused",
            "killed" => "killed",
            "exited" => "exited",
            other => other,
        }
    }
}

pub fn workers_dir(root: &Path) -> PathBuf {
    project_state_dir(root).join("workers")
}

/// Directory created by mx <= 0.1. Kept readable so existing workers survive
/// the rename.
fn legacy_agents_dir(root: &Path) -> PathBuf {
    project_state_dir(root).join("agents")
}

/// A temp file left by `atomic_write` is `<stem>.tmp.<pid>.<rand>`: a crash
/// between `File::create` and `rename` orphans it. Older than this, it is safe
/// to sweep; a live write finishes in milliseconds, so an hour never races one.
const TMP_STALE_SECS: u64 = 3600;

/// Run the orphaned-temp sweep at most once per process: `ensure_state` is on
/// every save and lock path, and the dashboard is long-lived.
static TMP_SWEPT: AtomicBool = AtomicBool::new(false);

pub fn ensure_state(root: &Path) -> Result<(), String> {
    let dir = workers_dir(root);
    ensure_dir(&dir).map_err(|e| format!("cannot create state directory: {}", e))?;
    // Startup hygiene: reap temp files a crashed writer left behind. The swap
    // keeps all but the first caller on a thread from rescanning the directory.
    if !TMP_SWEPT.swap(true, Ordering::Relaxed) {
        sweep_temp_files(&dir);
    }
    Ok(())
}

/// Remove `<stem>.tmp.<pid>.<rand>` files older than [`TMP_STALE_SECS`]. The
/// `.tmp.` infix plus a numeric pid and a non-`json` extension distinguishes
/// a temp file from a record whose name merely contains `.tmp.`.
fn sweep_temp_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) == Some("json") {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((_, tail)) = name.split_once(".tmp.") else {
            continue;
        };
        // tail is `<pid>.<rand>`; the leading segment must be a real pid.
        if !tail
            .split_once('.')
            .map(|(pid, _)| pid.parse::<u32>().is_ok())
            .unwrap_or(false)
        {
            continue;
        }
        let stale = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .map(|age| age.as_secs() > TMP_STALE_SECS)
            .unwrap_or(false);
        if stale {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Advisory project lock around read-modify-write sequences. Reads stay
/// lock-free because writes are atomic renames.
pub struct RegistryLock {
    /// `None` for a nested acquisition: the outermost guard owns the file.
    _file: Option<fs::File>,
    /// Which depth entry this guard owns, so drop releases exactly that one.
    key: Option<PathBuf>,
}

// The same lock is taken by `save`, by `worker::spawn`, and by callers that
// read-check-write a record. A second `flock` on another descriptor would
// either block or silently weaken the first lock, so nested acquisitions on
// the same thread are counted here instead. The file lock still serialises
// other threads and other processes.
thread_local! {
    static LOCK_DEPTH: RefCell<HashMap<PathBuf, usize>> = RefCell::new(HashMap::new());
}

pub fn lock(root: &Path) -> Result<RegistryLock, String> {
    ensure_state(root)?;
    let path = project_state_dir(root).join("workers.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| {
            format!(
                "cannot open {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    // Canonicalise so `/tmp/x` and `/tmp/x/` (or a relative spelling) share
    // one depth entry; otherwise a nested call would wait on our own lock.
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    let nested = LOCK_DEPTH.with(|depth| depth.borrow().get(&key).copied().unwrap_or(0));
    if nested > 0 {
        LOCK_DEPTH.with(|depth| {
            if let Some(count) = depth.borrow_mut().get_mut(&key) {
                *count += 1;
            }
        });
        return Ok(RegistryLock {
            _file: None,
            key: Some(key),
        });
    }
    lock_file(&file).map_err(|e| {
        format!(
            "cannot lock {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    LOCK_DEPTH.with(|depth| {
        depth.borrow_mut().insert(key.clone(), 1);
    });
    Ok(RegistryLock {
        _file: Some(file),
        key: Some(key),
    })
}

impl Drop for RegistryLock {
    fn drop(&mut self) {
        // Decrement the depth even for reentrant guards. Only the guard that
        // takes the count to zero releases the file lock, so dropping an inner
        // guard cannot unlock the registry while the outer scope still works.
        if let Some(key) = self.key.take() {
            LOCK_DEPTH.with(|depth| {
                let mut depth = depth.borrow_mut();
                match depth.get_mut(&key) {
                    Some(count) if *count > 1 => *count -= 1,
                    _ => {
                        depth.remove(&key);
                    }
                }
            });
        }
    }
}

/// How long [`lock`] waits for the project lock before failing. A plain
/// `flock` waits forever, so one wedged holder would hang every save, spawn
/// and status merge in the project with nothing to kill but the process. The
/// lock covers one read-modify-write of one record (a spawn's listing
/// included), so ten seconds is far past any healthy holder, and a timeout is
/// a failure the caller can report.
#[cfg(unix)]
const LOCK_TIMEOUT_SECS: u64 = 10;

/// `File::lock` is stable only after Rust 1.89. mx supports 1.85, so bind the
/// one POSIX lock call it needs. The fd stays owned by the guard; closing it
/// releases the lock after the manual unlock in `Drop` for the outermost guard.
#[cfg(unix)]
pub(crate) fn lock_file(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(LOCK_TIMEOUT_SECS);
    loop {
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if rc == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::WouldBlock {
            return Err(error);
        }
        if std::time::Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "another mx process holds the registry lock",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(not(unix))]
pub(crate) fn lock_file(_file: &fs::File) -> std::io::Result<()> {
    Ok(())
}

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
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0),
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
    static RECORD_STAMPS: RefCell<Memo> = RefCell::new(Memo::new());
    /// Bumped once per pass. A record whose `seen` is behind is gone, and the
    /// memo drops it; that costs one integer per record instead of the
    /// `PathBuf` clone a "paths seen this pass" set would need.
    static PASS: Cell<u32> = const { Cell::new(0) };
}

/// One record file as the last pass left it.
///
/// The key is the file name plus which of the two record directories it sits
/// in, not the full path: every file in a directory shares the directory
/// prefix, so keying on the path pays for the same 60-odd bytes twice per
/// record, once in the key and once in its heap string.
struct Remembered {
    /// 0 for `workers/`, 1 for the legacy `agents/` directory. A file name is
    /// only unique within one directory, and the directory is a constant per
    /// file, so a byte is the whole rule.
    dir: u8,
    file: Box<str>,
    stamp: RecordStamp,
    /// The record's own name, which is not the file's: `file_stem` truncates
    /// and hashes it, and older versions used other schemes, so only a parse
    /// can tell which record a file holds. `canonical` is memoised for the
    /// same reason: it needs a `file_stem` of the record's name, which would
    /// otherwise be formatted and compared once per record per pass.
    ///
    /// Both live on the heap with no spare capacity: a `String` cloned out of
    /// a parsed record carries its capacity along.
    name: Box<str>,
    canonical: bool,
    /// The generation (`PASS`) of the pass that read and decoded this file.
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
struct Memo {
    entries: Vec<Remembered>,
    fresh: Vec<Remembered>,
}

impl Memo {
    fn new() -> Self {
        Memo::default()
    }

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
pub struct Listing {
    /// Generation (`PASS`) of the pass that produced this list.
    pub pass: u32,
    pub workers: Vec<Worker>,
}

pub fn list(root: &Path) -> Result<Vec<Worker>, String> {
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
pub fn list_snapshot(root: &Path, previous: Option<Listing>) -> Result<Listing, String> {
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
    let pass = PASS.with(|p| {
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
        let dir_rank = if index == 0 { 1u8 } else { 0u8 };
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
                if entry.stamp == stamp && previous_pass >= entry.parsed {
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
            ranked.push(((dir_rank, canonical as u8, updated), at));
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
    // unique-name slots are the output order as-is: skip the rank_of/best/
    // emitted scaffolding and its three O(registry) allocations on every 2 s
    // refresh. A vanished file or a parsed record falls through to the general
    // path, which is also what a duplicate name needs.
    let order: Vec<usize> = if total == frozen && ranked.len() == total {
        (0..total).collect()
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
                    .and_modify(|b| if rank > *b { *b = rank })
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
    };
    let mut workers: Vec<Worker> = order
        .into_iter()
        .map(|at| slots[at].take().expect("a filled slot"))
        .collect();
    // `find` and `list` both consume this order; tree order keeps children
    // next to their parent in the dashboard.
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
    Ok(Listing { pass, workers })
}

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

/// Per-worker file a worker may write to report its own status.
/// Worker records (and the `mx_tools` policy inside them) are mounted
/// read-only to the worker, so a self-report travels through this channel
/// and the host merges it into the record.
pub fn status_channel(root: &Path, name: &str) -> PathBuf {
    project_state_dir(root)
        .join("status")
        .join(format!("{}.status", file_stem(name)))
}

/// Write a status channel. Called only when the record itself cannot be
/// written, which is every status write for a read-only caller.
pub fn write_status_channel(root: &Path, name: &str, status: &str) -> Result<(), String> {
    let path = status_channel(root, name);
    if let Some(parent) = path.parent() {
        ensure_dir(parent).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&parent.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // The channel may be a bind-mounted regular file, but its
    // parent directory is still read-only: a temp file plus rename cannot
    // work there. `prepare_status_channel` has already replaced a symlink
    // before the bind, so an in-place truncate is the right write.
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if !meta.file_type().is_file() {
            let _ = fs::remove_file(&path);
        }
    }
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .and_then(|mut file| file.write_all(format!("{}\n{}\n", status, now_secs()).as_bytes()))
        .map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })
}

/// `O_NOFOLLOW` for Linux (asm-generic and x86 value, `00400000`). Used to
/// refuse a symlink planted at a worker-writable status channel path. Spelled
/// here because the crate stays zero-dependency (no `libc`).
const O_NOFOLLOW: i32 = 0o400000;

/// Merge the pending status channels into an already-loaded worker list and
/// persist the ones that changed. A worker that cannot write its own
/// record, so they report through `<root>/.mx/status/<stem>.status`
/// and the host applies it here. One pass: the caller has already paid for the
/// listing. Returns how many records were updated.
///
/// `complete` says whether `workers` is the whole registry. Only then may a
/// channel with no matching record be dropped: a caller handed one worker
/// (`read_worker`, an MCP objective filter) would otherwise delete every
/// other worker's pending report. An incomplete list still *applies* what it
/// can match and leaves the rest on disk for the pass that reads them.
pub fn merge_status_channels_into(root: &Path, workers: &mut [Worker], complete: bool) -> usize {
    let dir = project_state_dir(root).join("status");
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    // Collect the channel paths first: a refresh with no pending report (the
    // common case) must not pay for the name index at all.
    let mut channels: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) == Some("status") {
            channels.push(path);
        }
    }
    if channels.is_empty() {
        return 0;
    }
    // Reuse key: file stem -> worker index, with every stem appended to one
    // buffer and keyed by a slice of it, so the whole index costs one
    // allocation instead of a `String` per worker.
    let mut stems = String::new();
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(workers.len());
    for w in workers.iter() {
        let start = stems.len();
        file_stem_into(&w.name, &mut stems);
        ranges.push((start, stems.len()));
    }
    let index: HashMap<&str, usize> = ranges
        .iter()
        .enumerate()
        .map(|(i, &(start, end))| (&stems[start..end], i))
        .collect();
    let mut persisted = 0;
    // A fallback listing, built at most once per pass and outside the lock, so
    // locating a renamed record never parses the whole registry while the
    // exclusive lock is held (which would block a concurrent save/spawn).
    let mut scan: Option<Vec<Worker>> = None;
    for path in channels {
        // The channel is worker-writable: refuse a symlink and cap the read so
        // a planted link to /dev/zero cannot stall the 2 s refresh.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() || meta.len() > 4096 {
            let _ = fs::remove_file(&path);
            continue;
        }
        // Re-open by the same path with O_NOFOLLOW: the worker controls this
        // directory and could replace the regular file with a symlink to
        // /dev/zero between the `symlink_metadata` above and a plain open,
        // which would then read forever and stall the 2 s refresh. O_NOFOLLOW
        // refuses that final-component symlink (ELOOP), and `.take(4096)`
        // bounds the read on the very same descriptor, so even a racing
        // replacement cannot exceed the cap.
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(&path)
        {
            Ok(file) => file,
            Err(_) => continue,
        };
        let mut text = String::new();
        if file.take(4096).read_to_string(&mut text).is_err() {
            continue;
        }
        let mut lines = text.lines();
        let Some(status) = lines.next().map(str::trim) else {
            continue;
        };
        if !matches!(
            status,
            "running" | "waiting" | "done" | "error" | "paused" | "killed"
        ) {
            let _ = fs::remove_file(&path);
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(&i) = index.get(stem) else {
            // Not in this caller's slice. Only a full listing can conclude the
            // record is gone; a filtered one must leave the report for the
            // pass that does hold it.
            if complete {
                let _ = fs::remove_file(&path);
            }
            continue;
        };
        let updated = lines
            .next()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(now_secs);
        let w = &mut workers[i];
        // A channel older than the record it would overwrite is stale: a newer
        // status is already on disk, and applying this one would move the
        // status backwards while `updated` stayed at the newer value.
        if updated < w.updated {
            let _ = fs::remove_file(&path);
            continue;
        }
        if status != &*w.status || updated > w.updated {
            // Locate the live record without scanning the whole registry under
            // the lock. The worker's own file name is the common case; a
            // renamed or legacy record falls back to a listing built outside
            // the lock and reused across the pass. The record itself is always
            // re-read fresh under the lock before it is written, so a
            // concurrent save/spawn/kill is never clobbered.
            let direct = workers_dir(root).join(format!("{}.json", file_stem(&w.name)));
            let record_path = match read_worker(&direct) {
                Ok(live) if &*live.name == &*w.name => direct,
                _ => {
                    if scan.is_none() {
                        scan = list(root).ok();
                    }
                    let target = scan
                        .as_ref()
                        .and_then(|workers| workers.iter().find(|a| &*a.name == &*w.name));
                    match target {
                        Some(target) => {
                            workers_dir(root).join(format!("{}.json", file_stem(&target.name)))
                        }
                        None => {
                            // A missing listing is a read error, not proof the
                            // record is gone: keep the channel for the next
                            // pass. Otherwise the record is gone (a concurrent
                            // forget removed it) — drop the channel and never
                            // recreate it from this stale snapshot.
                            if scan.is_none() {
                                continue;
                            }
                            let _ = fs::remove_file(&path);
                            continue;
                        }
                    }
                }
            };
            let Ok(_lock) = lock(root) else {
                continue;
            };
            // Re-read the live record under the lock: the location above ran
            // before the lock was held, so a concurrent write may have changed
            // or removed it. Match identity (created + session) against the
            // snapshot, as `restart_with` and `adopt_prime_identities` do.
            let live = match read_worker(&record_path) {
                Ok(live) if &*live.name == &*w.name => live,
                // Gone or replaced since location: keep the channel for the
                // pass that holds the fresh record rather than risk a wrong
                // write.
                _ => continue,
            };
            if live.created != w.created || live.session != w.session {
                // A different worker now holds this name (killed and respawned).
                // Its status is not ours to write; leave the channel for the
                // pass that holds the fresh record.
                continue;
            }
            // The snapshot was read before the lock, so the live record may
            // already be newer than this report: writing it would be the same
            // regression the snapshot check above just ruled out.
            if updated < live.updated {
                let _ = fs::remove_file(&path);
                continue;
            }
            // Apply the report onto the FRESH record so unrelated fields a
            // concurrent writer just changed survive, then persist that.
            let mut fresh = live;
            fresh.status = intern(status);
            fresh.updated = updated.max(fresh.updated);
            // A status merge is not crash-critical: skip the two fsyncs
            // `save` pays (the record is rebuilt from the channel on the next
            // pass if a crash loses it) and write atomically without them.
            let text = to_json(&fresh);
            if atomic_write_durable(&record_path, &text, false).is_ok() {
                // Keep the caller's snapshot truthful about what was persisted.
                w.status = fresh.status.clone();
                w.updated = fresh.updated;
                let _ = fs::remove_file(&path);
                persisted += 1;
            }
            // On failure the in-memory record is left as it was (the snapshot
            // stays truthful) and the channel is kept for the next run.
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    persisted
}

/// Derived file name (without extension) for a worker record. Also used for
/// the inbox cursor file so both share the same name mapping.
pub fn file_stem(name: &str) -> String {
    let mut out = String::new();
    file_stem_into(name, &mut out);
    out
}

/// Append the derived file name (without extension) for `name` to `out`,
/// reusing one buffer across many names instead of allocating a `String` each
/// time. The bytes match [`file_stem`] exactly: the slug, a dash, then the
/// full 64-bit FNV hash as 16 zero-padded lowercase hex digits (32 bits were
/// too easy to collide on for long names).
pub fn file_stem_into(name: &str, out: &mut String) {
    out.push_str(&crate::util::truncate_slug(name, 40));
    out.push('-');
    let hash = crate::util::fnv1a(name);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for shift in (0..64).step_by(4).rev() {
        out.push(HEX[((hash >> shift) & 0xf) as usize] as char);
    }
}

/// Read one worker record from an arbitrary path.
///
/// `mx master` walks the global store, where a record's directory — not a
/// project root it is handed — is what it has, so it cannot go through
/// [`list`]. The same symlink and size guards as the registry scan apply.
pub fn read_record(path: &Path) -> Result<Worker, String> {
    read_worker(path)
}

fn read_worker(path: &Path) -> Result<Worker, String> {
    // Records are written by mx and are a few hundred bytes. Refuse a symlink
    // or an oversized file: a hostile checkout could otherwise point a record
    // at /dev/zero or a multi-GB file and hang the 2 s dashboard refresh.
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() {
        return Err("not a regular file".to_string());
    }
    if meta.len() > 1 << 20 {
        return Err(format!("record is too large ({} bytes)", meta.len()));
    }
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    read_worker_text(&text).map_err(|e| {
        format!(
            "{}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e, false)
        )
    })
}

/// Fields of a worker record, read straight off the bytes.
///
/// The dashboard parses the whole registry every two seconds, so a full
/// `Json` document per record was the largest allocation source in the
/// program: an `Object` vec, a `String` per key and a `String` per value, all
/// dropped two seconds later. Records are written by mx and carry seventeen
/// known keys; a scanner that copies only the values it keeps, and skips the
/// rest without materialising them, removes that churn. It validates as it
/// goes (the same escapes, numbers and nesting rules as `Json::parse`) so a
/// truncated or corrupt record is still rejected instead of half-read.
fn read_worker_text(text: &str) -> Result<Worker, String> {
    let mut scan = Scan::new(text.as_bytes());
    scan.ws();
    scan.expect(b'{')?;
    let mut name = None;
    let mut harness = None;
    let mut task = None;
    let mut dir = None;
    let mut session = None;
    let mut created = None;
    let mut updated = None;
    let mut status = None;
    let mut orchestrator = None;
    let mut parent = None;
    let mut depth = None;
    let mut socket = None;
    let mut prime_session_file = None;
    let mut prime_session_id = None;
    let mut mx_tools = None;
    let mut objective = None;
    let mut model = None;
    let mut first = true;
    loop {
        scan.ws();
        if scan.peek() == Some(b'}') {
            scan.pos += 1;
            break;
        }
        if !first {
            scan.expect(b',')?;
            scan.ws();
        }
        first = false;
        let key = scan.string()?;
        scan.ws();
        scan.expect(b':')?;
        scan.ws();
        // The first occurrence wins, matching what the key lookup used to do
        // for a record with a duplicated key.
        match key.as_str() {
            "name" if name.is_none() => name = Some(scan.string()?),
            "harness" if harness.is_none() => harness = Some(scan.string()?),
            "task" if task.is_none() => task = Some(scan.string()?),
            "dir" if dir.is_none() => dir = Some(scan.string()?),
            "session" if session.is_none() => session = Some(scan.string()?),
            "created" if created.is_none() => created = scan.u64()?,
            "updated" if updated.is_none() => updated = scan.u64()?,
            "status" if status.is_none() => status = Some(scan.string()?),
            "orchestrator" if orchestrator.is_none() => orchestrator = Some(scan.string()?),
            "parent" if parent.is_none() => parent = Some(scan.string()?),
            "depth" if depth.is_none() => depth = scan.u64()?,
            "socket" if socket.is_none() => socket = Some(scan.string()?),
            "prime_session_file" if prime_session_file.is_none() => {
                prime_session_file = scan.nullable_string()?
            }
            "prime_session_id" if prime_session_id.is_none() => {
                prime_session_id = scan.nullable_string()?
            }
            "mx_tools" if mx_tools.is_none() => mx_tools = scan.string_array()?,
            "objective" if objective.is_none() => objective = Some(scan.string()?),
            "model" if model.is_none() => model = Some(scan.string()?),
            _ => scan.skip_value(0)?,
        }
    }
    scan.ws();
    if scan.pos != scan.b.len() {
        return Err(format!("unexpected trailing input at char {}", scan.pos));
    }
    let name = name.ok_or("missing name")?;
    let session = session.ok_or("missing session")?;
    let created = created.unwrap_or_else(now_secs);
    Ok(Worker {
        name: name.into(),
        harness: intern(&harness.unwrap_or_else(|| "claude".to_string())),
        task: task.unwrap_or_default().into(),
        dir: PathBuf::from(dir.unwrap_or_else(|| ".".to_string())).into(),
        session: session.into(),
        created,
        updated: updated.unwrap_or(created),
        status: intern(&status.unwrap_or_else(|| "waiting".to_string())),
        orchestrator: orchestrator.unwrap_or_default().into(),
        parent: parent.unwrap_or_default().into(),
        depth: depth.unwrap_or(0) as usize,
        socket: intern(&socket.unwrap_or_default()),
        prime_session_file: prime_session_file
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .map(Box::from),
        prime_session_id: prime_session_id
            .filter(|s| !s.trim().is_empty())
            .map(Box::from),
        mx_tools,
        objective: objective.unwrap_or_default().into(),
        model: intern(&model.unwrap_or_default()),
        // Not in the record: a parsed worker has not been judged yet.
        health: crate::worker::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    })
}

/// Low-level JSON scanning primitives shared by both document readers: the
/// streaming `Scan` over a worker record and the materialising `JsonParser`
/// over `settings.json`. They operate on the document bytes plus a
/// caller-owned cursor, so the escape, UTF-8 and literal rules live in exactly
/// one place and the two scanners cannot drift apart. Each caller only layers
/// its own value handling on top (`skip_value` vs `value`).
fn scan_slice(b: &[u8], start: usize, end: usize) -> Result<&str, String> {
    std::str::from_utf8(&b[start..end]).map_err(|_| "invalid UTF-8 in string".to_string())
}

/// Four hex digits of a `\u` escape.
fn scan_hex4(b: &[u8], pos: &mut usize) -> Result<u32, String> {
    let mut code = 0u32;
    for _ in 0..4 {
        let byte = b.get(*pos).copied().ok_or("truncated unicode escape")?;
        *pos += 1;
        let digit = match byte {
            b'0'..=b'9' => (byte - b'0') as u32,
            b'a'..=b'f' => (byte - b'a' + 10) as u32,
            b'A'..=b'F' => (byte - b'A' + 10) as u32,
            _ => return Err("invalid unicode escape".to_string()),
        };
        code = code * 16 + digit;
    }
    Ok(code)
}

/// Match a bare literal (`true`/`false`/`null`) at the cursor, advancing past
/// it on success.
fn scan_literal(b: &[u8], pos: &mut usize, word: &[u8]) -> Result<(), String> {
    if b[*pos..].starts_with(word) {
        *pos += word.len();
        Ok(())
    } else {
        Err(format!(
            "invalid literal, expected `{}`",
            String::from_utf8_lossy(word)
        ))
    }
}

/// Decode a JSON string starting at the cursor into `out`; shared by the kept
/// and skipped paths of both scanners, since the escape rules are the same and
/// skipping still has to validate them.
fn scan_string_into(b: &[u8], pos: &mut usize, out: &mut String) -> Result<(), String> {
    match b.get(*pos).copied() {
        Some(b'"') => *pos += 1,
        Some(found) => {
            return Err(format!(
                "expected `{}` but found `{}` at char {}",
                char::from(b'"'),
                char::from(found),
                *pos
            ))
        }
        None => return Err(format!("expected `{}` but input ended", char::from(b'"'))),
    }
    let mut run = *pos;
    loop {
        match b.get(*pos).copied() {
            None => return Err("unterminated string".to_string()),
            Some(b'"') => {
                out.push_str(scan_slice(b, run, *pos)?);
                *pos += 1;
                return Ok(());
            }
            Some(b'\\') => {
                out.push_str(scan_slice(b, run, *pos)?);
                *pos += 1;
                match b.get(*pos).copied() {
                    Some(b'n') => {
                        out.push('\n');
                        *pos += 1;
                    }
                    Some(b'r') => {
                        out.push('\r');
                        *pos += 1;
                    }
                    Some(b't') => {
                        out.push('\t');
                        *pos += 1;
                    }
                    Some(b'b') => {
                        out.push('\u{8}');
                        *pos += 1;
                    }
                    Some(b'f') => {
                        out.push('\u{c}');
                        *pos += 1;
                    }
                    Some(b'"') => {
                        out.push('"');
                        *pos += 1;
                    }
                    Some(b'\\') => {
                        out.push('\\');
                        *pos += 1;
                    }
                    Some(b'/') => {
                        out.push('/');
                        *pos += 1;
                    }
                    Some(b'u') => {
                        *pos += 1;
                        let code = scan_hex4(b, pos)?;
                        if (0xd800..=0xdbff).contains(&code) {
                            if b.get(*pos).copied() != Some(b'\\') {
                                return Err("unpaired surrogate in string".to_string());
                            }
                            *pos += 1;
                            if b.get(*pos).copied() != Some(b'u') {
                                return Err("unpaired surrogate in string".to_string());
                            }
                            *pos += 1;
                            let low = scan_hex4(b, pos)?;
                            if !(0xdc00..=0xdfff).contains(&low) {
                                return Err("invalid surrogate pair".to_string());
                            }
                            let combined = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                            out.push(char::from_u32(combined).ok_or("invalid unicode codepoint")?);
                        } else {
                            out.push(char::from_u32(code).ok_or("invalid unicode codepoint")?);
                        }
                        // `scan_hex4` consumed the digits; the next byte starts
                        // a fresh raw run.
                        run = *pos;
                        continue;
                    }
                    Some(byte) => return Err(format!("invalid escape `\\{}`", char::from(byte))),
                    None => return Err("unterminated escape".to_string()),
                }
                run = *pos;
            }
            Some(_) => *pos += 1,
        }
    }
}

fn scan_string(b: &[u8], pos: &mut usize) -> Result<String, String> {
    let mut out = String::new();
    scan_string_into(b, pos, &mut out)?;
    Ok(out)
}

/// Byte cursor over one record. See `read_worker_text`.
struct Scan<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Scan<'a> {
    fn new(b: &'a [u8]) -> Self {
        Scan { b, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        match self.peek() {
            Some(found) if found == byte => {
                self.pos += 1;
                Ok(())
            }
            Some(found) => Err(format!(
                "expected `{}` but found `{}` at char {}",
                char::from(byte),
                char::from(found),
                self.pos
            )),
            None => Err(format!("expected `{}` but input ended", char::from(byte))),
        }
    }

    /// Decode a JSON string into `out`; used by both the kept and skipped
    /// paths, since the escape rules are the same and skipping still has to
    /// validate them.
    fn string_into(&mut self, out: &mut String) -> Result<(), String> {
        scan_string_into(self.b, &mut self.pos, out)
    }

    fn slice(&self, start: usize, end: usize) -> Result<&'a str, String> {
        scan_slice(self.b, start, end)
    }

    fn string(&mut self) -> Result<String, String> {
        scan_string(self.b, &mut self.pos)
    }

    /// A string value, or `None` for JSON `null`.
    fn nullable_string(&mut self) -> Result<Option<String>, String> {
        if self.b[self.pos..].starts_with(b"null") {
            self.pos += 4;
            return Ok(None);
        }
        self.string().map(Some)
    }

    /// `mx_tools`: an array of strings, or `None` for an explicit `null` (how
    /// `write_json` spells "no policy", which means every tool). Any other
    /// non-array is an error: a present key that is neither an array nor `null`
    /// is a corrupt policy, not an absent one, and `None` is unrestricted, so
    /// reading `"mx_tools": "none"` as `None` would let a hand-edited record
    /// widen a restricted worker's policy instead of failing the record.
    /// Non-string members are dropped, matching the old
    /// `filter_map(Json::as_str)` behaviour.
    fn string_array(&mut self) -> Result<Option<Vec<String>>, String> {
        if self.peek() == Some(b'n') {
            self.skip_value(0)?;
            return Ok(None);
        }
        if self.peek() != Some(b'[') {
            return Err("mx_tools must be an array or null".to_string());
        }
        self.pos += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Some(items));
        }
        loop {
            self.ws();
            if self.peek() == Some(b'"') {
                items.push(self.string()?);
            } else {
                self.skip_value(0)?;
            }
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Some(items));
                }
                _ => return Err("expected `,` or `]` in array".to_string()),
            }
        }
    }

    /// A JSON integer as `u64`. Floats, exponents and negatives are valid JSON
    /// and yield `None`, matching `Json::as_u64`.
    fn u64(&mut self) -> Result<Option<u64>, String> {
        let start = self.pos;
        if self.peek() == Some(b'"') {
            // Not a number; still consume it so the record stays in sync.
            self.skip_value(0)?;
            return Ok(None);
        }
        self.skip_value(0)?;
        let raw = self.slice(start, self.pos)?;
        Ok(raw.parse::<u64>().ok())
    }

    fn literal(&mut self, word: &[u8]) -> Result<(), String> {
        scan_literal(self.b, &mut self.pos, word)
    }

    /// Validate and step over one value without building it.
    fn skip_value(&mut self, depth: usize) -> Result<(), String> {
        if depth > 64 {
            return Err("JSON nesting too deep".to_string());
        }
        self.ws();
        match self.peek() {
            None => Err("unexpected end of input".to_string()),
            Some(b'"') => {
                let mut sink = String::new();
                self.string_into(&mut sink)
            }
            Some(b'{') => {
                self.pos += 1;
                self.ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.ws();
                    let mut key = String::new();
                    self.string_into(&mut key)?;
                    self.ws();
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err("expected `,` or `}` in object".to_string()),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err("expected `,` or `]` in array".to_string()),
                    }
                }
            }
            Some(b't') => self.literal(b"true"),
            Some(b'f') => self.literal(b"false"),
            Some(b'n') => self.literal(b"null"),
            Some(byte) if byte == b'-' || byte.is_ascii_digit() => {
                let start = self.pos;
                while matches!(
                    self.peek(),
                    Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                ) {
                    self.pos += 1;
                }
                let raw = self.slice(start, self.pos)?;
                let body = raw.strip_prefix('-').unwrap_or(raw);
                let (mantissa, exponent) = match body.find(['e', 'E']) {
                    Some(i) => (&body[..i], Some(&body[i + 1..])),
                    None => (body, None),
                };
                let (int_part, frac) = match mantissa.find('.') {
                    Some(i) => (&mantissa[..i], Some(&mantissa[i + 1..])),
                    None => (mantissa, None),
                };
                let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                let int_ok = digits(int_part) && (int_part == "0" || !int_part.starts_with('0'));
                let exp_ok = match exponent {
                    None => true,
                    Some(e) => digits(e.strip_prefix(['+', '-']).unwrap_or(e)),
                };
                if int_ok && frac.map(digits).unwrap_or(true) && exp_ok {
                    Ok(())
                } else {
                    Err(format!("invalid number `{}`", raw))
                }
            }
            Some(byte) => Err(format!(
                "unexpected `{}` at char {}",
                char::from(byte),
                self.pos
            )),
        }
    }
}

/// The record's JSON fields in a fixed order, written straight into `out` and
/// shared by the on-disk format and the `--json` line output so a new field
/// cannot go into one and miss the other. `presentation` selects the `--json`
/// view: the status goes through `status_label()` and the derived `has_outbox`
/// probe is appended before `objective`, which must stay last because
/// `mx worker list --json` and the MCP `list_workers` tool share this array.
/// `pretty` switches between the indented on-disk layout and the single line.
fn write_json(out: &mut String, w: &Worker, presentation: bool, pretty: bool) {
    let optional_string =
        |value: Option<&str>| value.map(json_string).unwrap_or_else(|| "null".to_string());
    let mx_tools = w
        .mx_tools
        .as_ref()
        .map(|names| {
            format!(
                "[{}]",
                names
                    .iter()
                    .map(|n| json_string(n))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .unwrap_or_else(|| "null".to_string());
    let mut first = true;
    // Append one `"key":value` pair, separated and indented for the active
    // layout, without building an intermediate `Vec` or a `format!` per field.
    macro_rules! field {
        ($k:expr, $v:expr) => {{
            if pretty {
                out.push_str(if first { "\n  " } else { ",\n  " });
            } else if !first {
                out.push(',');
            }
            first = false;
            out.push('"');
            out.push_str($k);
            out.push_str(if pretty { "\": " } else { "\":" });
            out.push_str(&$v);
        }};
    }
    out.push('{');
    field!("name", json_string(&w.name));
    field!("harness", json_string(&w.harness));
    field!("task", json_string(&w.task));
    field!("dir", json_string(&w.dir.to_string_lossy()));
    field!("session", json_string(&w.session));
    field!("created", w.created.to_string());
    field!("updated", w.updated.to_string());
    field!(
        "status",
        json_string(if presentation {
            w.status_label()
        } else {
            &w.status
        })
    );
    field!("orchestrator", json_string(&w.orchestrator));
    field!("parent", json_string(&w.parent));
    field!("depth", w.depth.to_string());
    field!("socket", json_string(&w.socket));
    field!(
        "prime_session_file",
        optional_string(
            w.prime_session_file
                .as_ref()
                .map(|p| p.to_string_lossy())
                .as_deref(),
        )
    );
    field!(
        "prime_session_id",
        optional_string(w.prime_session_id.as_deref())
    );
    field!("mx_tools", mx_tools);
    if presentation {
        // Lets `mx worker inbox --all` and its consumers see which workers
        // have an outbox without probing the filesystem per record.
        field!("has_outbox", crate::inbox::has_outbox(w).to_string());
    }
    field!("objective", json_string(&w.objective));
    field!("model", json_string(&w.model));
    if presentation {
        // Liveness comes from the last `refresh_statuses` pass, not from the
        // record: a wedged harness keeps `status: "running"`, and `wait` must
        // be able to tell the two apart. `unknown` means nobody refreshed this
        // record yet.
        field!("health", json_string(w.health.as_str()));
        field!("idle", w.idle.to_string());
        field!(
            "last_output_secs",
            w.last_output_secs
                .map(|secs| secs.to_string())
                .unwrap_or_else(|| "null".to_string())
        );
    }
    let _ = first;
    if pretty {
        out.push_str("\n}\n");
    } else {
        out.push('}');
    }
}

/// One-line JSON for `--json` consumers. The on-disk format stays readable,
/// but line-delimited consumers (CLI scripts, the OMP extension) need a single
/// line per record.
pub fn to_json_line(w: &Worker) -> String {
    let mut out = String::new();
    write_json(&mut out, w, true, false);
    out
}

/// The on-disk record, pretty-printed and storing the raw status: the file
/// is what `parse` reads back, so it keeps the lifecycle value as recorded
/// rather than its presentation label.
pub fn to_json(worker: &Worker) -> String {
    let mut out = String::new();
    write_json(&mut out, worker, false, true);
    out
}

/// Workers ordered depth-first, so the dashboard can render a tree.
///
/// Children are bucketed under their parent in one pass and the walk is
/// iterative, so the cost is linear in the registry size instead of a scan per
/// parent. A record whose `parent` names nobody is emitted at the root, which
/// keeps orphans and older-version records visible.
pub fn tree_order(workers: &[Worker]) -> Vec<(usize, usize)> {
    // Bucket 0 is the walk order: roots first, then every record, so an orphan
    // that hangs off a missing parent still shows up at the root. Every other
    // bucket is the child list of one worker name, in ascending index order.
    //
    // Counting sort into one flat buffer instead of a `Vec<Vec<usize>>` (a heap
    // allocation per distinct parent): two linear passes and O(n) space, so a
    // deep tree no longer costs hundreds of small allocations per refresh. The
    // emitted order is byte-for-byte what the per-parent-Vec walk produced.
    let n = workers.len();
    let mut by_parent: HashMap<&str, usize> = HashMap::new();
    // counts[b] = number of slots in bucket b; bucket ids start at 1 for parents.
    let mut counts: Vec<usize> = vec![0];
    let mut roots = 0usize;
    for worker in workers {
        if worker.parent.is_empty() {
            roots += 1;
            continue;
        }
        let bucket = match by_parent.get(&*worker.parent) {
            Some(&bucket) => bucket,
            None => {
                let bucket = counts.len();
                counts.push(0);
                by_parent.insert(&*worker.parent, bucket);
                bucket
            }
        };
        counts[bucket] += 1;
    }
    // Bucket 0 holds the roots followed by every record.
    counts[0] = roots + n;

    // name_bucket[i] = bucket to descend into for worker i's own name, or 0
    // (the root bucket, never a real parent) when nobody lists it as a parent.
    let mut name_bucket = vec![0usize; n];
    for (i, worker) in workers.iter().enumerate() {
        name_bucket[i] = by_parent.get(&*worker.name).copied().unwrap_or(0);
    }

    // Prefix sums give each bucket its slice of the flat buffer; `cursor` is
    // the running write position per bucket (stable fill keeps index order).
    let total: usize = counts.iter().sum();
    let mut offsets = Vec::with_capacity(counts.len());
    let mut acc = 0;
    for &count in &counts {
        offsets.push(acc);
        acc += count;
    }
    let mut cursor = offsets.clone();
    let mut flat = vec![0usize; total];
    for (i, worker) in workers.iter().enumerate() {
        if worker.parent.is_empty() {
            continue;
        }
        let bucket = by_parent[&*worker.parent];
        flat[cursor[bucket]] = i;
        cursor[bucket] += 1;
    }
    // Bucket 0: roots (ascending) then all records (ascending).
    for (i, worker) in workers.iter().enumerate() {
        if worker.parent.is_empty() {
            flat[cursor[0]] = i;
            cursor[0] += 1;
        }
    }
    for i in 0..n {
        flat[cursor[0]] = i;
        cursor[0] += 1;
    }

    let mut seen = vec![false; n];
    let mut result = Vec::with_capacity(n);
    // (bucket, next child, depth). Only unseen records are emitted, so a
    // record reachable twice - or a parent cycle - cannot loop forever.
    let mut stack: Vec<(usize, usize, usize)> = vec![(0, 0, 0)];
    while let Some(&(bucket, position, depth)) = stack.last() {
        let start = offsets[bucket];
        if position >= counts[bucket] {
            stack.pop();
            continue;
        }
        if let Some(frame) = stack.last_mut() {
            frame.1 += 1;
        }
        let i = flat[start + position];
        if seen[i] {
            continue;
        }
        seen[i] = true;
        result.push((i, depth));
        let child_bucket = name_bucket[i];
        if child_bucket != 0 {
            stack.push((child_bucket, 0, depth + 1));
        }
    }
    result
}

pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    json_string_into(&mut out, s);
    out
}

/// Append the JSON string literal for `s` to `out` without allocating.
pub fn json_string_into(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                out.push_str(&format!("\\u{:04x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Shared lightweight JSON value, used by the state files and the MCP server.
#[derive(Debug, Clone)]
pub enum Json {
    Null,
    Bool(bool),
    /// The literal as written. Kept raw so floats, exponents and large
    /// integers survive a read-modify-write of a file mx does not own.
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn parse(text: &str) -> Result<Json, String> {
        let mut parser = JsonParser {
            text: text.as_bytes(),
            pos: 0,
            depth: 0,
        };
        let value = parser.value()?;
        parser.skip_ws();
        if parser.pos != parser.text.len() {
            return Err(format!("unexpected trailing input at char {}", parser.pos));
        }
        Ok(value)
    }

    pub fn as_object(&self) -> Option<&Vec<(String, Json)>> {
        match self {
            Json::Object(items) => Some(items),
            _ => None,
        }
    }

    /// Mutable view for read-modify-write of files mx shares with a harness,
    /// such as `.pi/mcp.json`.
    pub fn as_object_mut(&mut self) -> Option<&mut Vec<(String, Json)>> {
        match self {
            Json::Object(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }

    /// String array helper, used by MCP tool arguments.
    pub fn as_array_strings(&self) -> Option<Vec<String>> {
        match self {
            Json::Array(items) => items
                .iter()
                .map(|v| v.as_str().map(|s| s.to_string()))
                .collect(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Number(n) => n.parse().ok(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Serialize a value as compact JSON. Used to rewrite settings files that
    /// mx only partially owns, so untouched keys keep their exact meaning.
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.write_into(&mut out);
        out
    }

    /// Append the compact JSON form of `self` to `out` without allocating a
    /// throwaway `String` per value. `to_json` is the owned wrapper around this.
    pub fn write_into(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Number(n) => out.push_str(n),
            Json::String(s) => json_string_into(out, s),
            Json::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_into(out);
                }
                out.push(']');
            }
            Json::Object(items) => {
                out.push('{');
                for (i, (k, v)) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    json_string_into(out, k);
                    out.push(':');
                    v.write_into(out);
                }
                out.push('}');
            }
        }
    }

    /// Readable rendering, used when mx edits a configuration file it shares
    /// with the user (Prime Agent's settings keep their shape this way).
    pub fn to_json_pretty(&self) -> String {
        let mut out = String::new();
        write_pretty(self, 0, &mut out);
        out
    }
}

fn write_pretty(value: &Json, indent: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match value {
        Json::Object(items) if !items.is_empty() => {
            out.push_str("{\n");
            for (i, (key, item)) in items.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                out.push_str(&json_string(key));
                out.push_str(": ");
                write_pretty(item, indent + 1, out);
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(indent));
            out.push('}');
        }
        Json::Array(items) if !items.is_empty() => {
            let flat = items
                .iter()
                .all(|v| !matches!(v, Json::Object(_) | Json::Array(_)));
            if flat {
                out.push('[');
                out.push_str(
                    &items
                        .iter()
                        .map(Json::to_json)
                        .collect::<Vec<_>>()
                        .join(", "),
                );
                out.push(']');
            } else {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    out.push_str(&pad(indent + 1));
                    write_pretty(item, indent + 1, out);
                    if i + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&pad(indent));
                out.push(']');
            }
        }
        other => out.push_str(&other.to_json()),
    }
}

struct JsonParser<'a> {
    /// The document bytes. Walking bytes instead of a `Vec<char>` avoids a
    /// 4x copy of every record: a record is read, parsed and dropped on each
    /// dashboard refresh, so the copy was pure waste. Multi-byte characters
    /// only appear inside string bodies, where the runs between escapes are
    /// copied as a slice, so the byte walk stays valid UTF-8.
    text: &'a [u8],
    pos: usize,
    /// Guards against stack overflow on hostile or corrupt input: a single
    /// deeply nested file must never abort the whole CLI.
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn expect(&mut self, expected: char) -> Result<(), String> {
        match self.next() {
            Some(byte) if byte == expected as u8 => Ok(()),
            Some(byte) => Err(format!(
                "expected `{}` but found `{}` at char {}",
                expected,
                char::from(byte),
                self.pos - 1
            )),
            None => Err(format!("expected `{}` but input ended", expected)),
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        if self.depth > 64 {
            return Err("JSON nesting too deep".to_string());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Json::String),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(byte) if byte == b'-' || byte.is_ascii_digit() => self.number(),
            Some(byte) => Err(format!(
                "unexpected `{}` at char {}",
                char::from(byte),
                self.pos
            )),
            None => Err("unexpected end of input".to_string()),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        scan_literal(self.text, &mut self.pos, word.as_bytes())
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        // JSON numbers: optional sign, digits, optional fraction, optional
        // exponent. Floats matter: `settings.json` stores them (compaction
        // thresholds, timeouts), and dropping the fraction would corrupt it.
        while matches!(
            self.peek(),
            Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
        ) {
            self.pos += 1;
        }
        // The scanned window is ASCII by construction, so this cannot fail on
        // valid UTF-8 input.
        let raw = std::str::from_utf8(&self.text[start..self.pos])
            .map_err(|_| "invalid number".to_string())?
            .to_string();
        let valid = {
            let body = raw.strip_prefix('-').unwrap_or(&raw);
            let (mantissa, exponent) = match body.find(['e', 'E']) {
                Some(i) => (&body[..i], Some(&body[i + 1..])),
                None => (body, None),
            };
            let (int_part, frac) = match mantissa.find('.') {
                Some(i) => (&mantissa[..i], Some(&mantissa[i + 1..])),
                None => (mantissa, None),
            };
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            // JSON has no leading zeros: `0` and `0.5` are valid, `01` is not.
            let int_ok = digits(int_part) && (int_part == "0" || !int_part.starts_with('0'));
            let exp_ok = match exponent {
                None => true,
                Some(e) => {
                    let e = e.strip_prefix(['+', '-']).unwrap_or(e);
                    digits(e)
                }
            };
            int_ok && frac.map(digits).unwrap_or(true) && exp_ok
        };
        if !valid {
            return Err(format!("invalid number `{}`", raw));
        }
        Ok(Json::Number(raw))
    }

    fn string(&mut self) -> Result<String, String> {
        scan_string(self.text, &mut self.pos)
    }

    fn array(&mut self) -> Result<Json, String> {
        self.depth += 1;
        let result = self.array_inner();
        self.depth -= 1;
        result
    }

    fn array_inner(&mut self) -> Result<Json, String> {
        self.expect('[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(Vec::new()));
        }
        let mut items = Vec::new();
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b']') => return Ok(Json::Array(items)),
                _ => return Err("expected `,` or `]` in array".to_string()),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.depth += 1;
        let result = self.object_inner();
        self.depth -= 1;
        result
    }

    fn object_inner(&mut self) -> Result<Json, String> {
        self.expect('{')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(items));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(':')?;
            let value = self.value()?;
            items.push((key, value));
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b'}') => return Ok(Json::Object(items)),
                _ => return Err("expected `,` or `}` in object".to_string()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::TempRoot;

    #[test]
    fn json_round_trip() {
        let worker = Worker {
            name: "review \"auth\"".into(),
            harness: "claude".into(),
            task: "line1\nline2\t$x".into(),
            dir: PathBuf::from("/tmp/a b").into(),
            session: "mx-review".into(),
            created: 1,
            updated: 2,
            status: "running".into(),
            orchestrator: "main".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        let text = to_json(&worker);
        let parsed = Json::parse(&text).unwrap();
        let obj = parsed.as_object().unwrap();
        let field = |key: &str| obj.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        assert_eq!(field("name").and_then(Json::as_str), Some(&*worker.name));
        assert_eq!(field("task").and_then(Json::as_str), Some(&*worker.task));
        assert_eq!(field("updated").and_then(Json::as_u64), Some(2));
        assert!(matches!(field("prime_session_file"), Some(Json::Null)));
        assert!(matches!(field("prime_session_id"), Some(Json::Null)));
        let line = to_json_line(&worker);
        assert!(line.contains("\"prime_session_file\":null"), "{}", line);
        assert!(line.contains("\"prime_session_id\":null"), "{}", line);
    }

    /// The record is what `respawn_record` compares to detect a concurrent
    /// edit, so presentation-only liveness must not change a single byte of
    /// it — including across a write, read and second write.
    #[test]
    fn a_write_read_write_round_trip_is_byte_identical() {
        let root = TempRoot::new("regroundtrip");
        ensure_state(&root).unwrap();
        let mut worker = sample("round trip", 7);
        worker.health = crate::worker::Health::Stalled;
        worker.last_output_secs = Some(320);
        save(&root, &worker).unwrap();
        let loaded = find(&root, "round trip").unwrap().unwrap();
        let text = to_json(&loaded);
        save(&root, &loaded).unwrap();
        let again = find(&root, "round trip").unwrap().unwrap();
        assert_eq!(to_json(&again), text);
        assert!(!text.contains("health"), "{text}");
        assert!(!text.contains("last_output_secs"), "{text}");
    }

    /// `list --json` is the only place a wedged harness becomes visible: the
    /// record still says `running`, so the health word and the age of the last
    /// output are appended to the presentation line.
    #[test]
    fn liveness_is_presentation_only() {
        let mut worker = sample("wedged", 1);
        assert!(
            to_json_line(&worker).contains("\"health\":\"unknown\""),
            "{}",
            to_json_line(&worker)
        );
        worker.health = crate::worker::Health::Stalled;
        worker.last_output_secs = Some(320);
        let line = to_json_line(&worker);
        assert!(line.contains("\"health\":\"stalled\""), "{line}");
        assert!(line.contains("\"last_output_secs\":320"), "{line}");
        assert!(!to_json(&worker).contains("health"), "{}", to_json(&worker));
    }

    #[test]
    fn old_records_without_prime_fields_still_load() {
        let root = TempRoot::new("regprime-old");
        ensure_state(&root).unwrap();
        let path = workers_dir(&root).join("legacy.json");
        std::fs::write(
            &path,
            r#"{"name":"legacy","harness":"claude","task":"old","dir":"/tmp","session":"mx-legacy","created":1,"updated":1,"status":"waiting","orchestrator":"main","parent":"","depth":0,"socket":""}"#,
        )
        .unwrap();
        let worker = read_worker(&path).unwrap();
        assert_eq!(worker.name, "legacy".into());
        assert!(worker.prime_session_file.is_none());
        assert!(worker.prime_session_id.is_none());
        // Saving an old record writes explicit nulls so a later read has the
        // same shape as a new record.
        save(&root, &worker).unwrap();
        let saved = find(&root, "legacy").unwrap().unwrap();
        let saved_path = workers_dir(&root).join(format!("{}.json", file_stem(&saved.name)));
        let text = std::fs::read_to_string(&saved_path).unwrap();
        assert!(text.contains("\"prime_session_file\": null"), "{text}");
        assert!(text.contains("\"prime_session_id\": null"), "{text}");
    }

    #[test]
    fn prime_identity_survives_a_json_round_trip() {
        let root = TempRoot::new("regprime-id");
        ensure_state(&root).unwrap();
        let worker = Worker {
            name: "prime".into(),
            harness: "prime".into(),
            task: "keep it".into(),
            dir: PathBuf::from("/tmp").into(),
            session: "mx-prime".into(),
            created: 3,
            updated: 4,
            status: "waiting".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: Some(PathBuf::from("/tmp/sessions/a b.jsonl").into()),
            prime_session_id: Some("01a1d1a4-bf7b-76ac-beb0-05463bc29971".into()),
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        save(&root, &worker).unwrap();
        let loaded = find(&root, "prime").unwrap().unwrap();
        assert_eq!(loaded.prime_session_file, worker.prime_session_file);
        assert_eq!(loaded.prime_session_id, worker.prime_session_id);
        let line = to_json_line(&loaded);
        assert!(line.contains("\"prime_session_id\":\"01a1d1a4-bf7b-76ac-beb0-05463bc29971\""));
        assert!(line.contains("/tmp/sessions/a b.jsonl"));
    }

    #[test]
    fn parses_unicode_escapes_and_nested_values() {
        let value = Json::parse(
            r#"{"name":"caf\u00e9 \ud83d\ude80","numbers":[1,2],"nested":{"ok":true},"none":null}"#,
        )
        .unwrap();
        let obj = value.as_object().unwrap();
        let name = obj
            .iter()
            .find(|(k, _)| k == "name")
            .unwrap()
            .1
            .as_str()
            .unwrap();
        assert_eq!(name, "café 🚀");
        assert!(Json::parse("{\"a\":").is_err());
        assert!(Json::parse("{} trailing").is_err());
    }

    #[test]
    fn fractional_ids_keep_their_exact_text() {
        let value =
            Json::parse("{\"jsonrpc\":\"2.0\",\"id\":1.5,\"method\":\"tools/list\"}").unwrap();
        let obj = value.as_object().unwrap();
        let id = obj.iter().find(|(k, _)| k == "id").unwrap();
        assert!(matches!(id.1, Json::Number(ref n) if n == "1.5"));
        // The id must round-trip as a number, not become null or a string.
        assert_eq!(id.1.to_json(), "1.5");
    }

    #[test]
    fn exponents_and_negative_numbers_parse() {
        for raw in ["-2", "0", "2.0", "1e3", "-1.5e-4"] {
            let value = Json::parse(raw).unwrap();
            assert_eq!(value.to_json(), raw);
        }
        assert!(Json::parse("01").is_err());
        assert!(Json::parse("1.").is_err());
        assert!(Json::parse("-").is_err());
    }

    #[test]
    fn nesting_limit_is_still_enforced() {
        let deep = "[".repeat(80) + &"]".repeat(80);
        assert!(Json::parse(&deep).is_err());
        let ok = "[".repeat(40) + &"]".repeat(40);
        assert!(Json::parse(&ok).is_ok());
    }

    #[test]
    fn nested_locks_are_reentrant_on_one_thread() {
        let root = TempRoot::new("reglock");
        std::fs::create_dir_all(&root).unwrap();
        let outer = lock(&root).unwrap();
        // `save` takes the lock itself; it must not deadlock under `outer`.
        let worker = Worker {
            name: "locked".into(),
            harness: "omp".into(),
            task: "".into(),
            dir: root.to_path_buf().into(),
            session: "mx-locked".into(),
            created: 1,
            updated: 1,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        save(&root, &worker).unwrap();
        drop(outer);
        // The outer guard still owns the file: a fresh acquisition in this
        // thread remains reentrant and must succeed immediately.
        let again = lock(&root).unwrap();
        drop(again);
    }

    #[test]
    fn a_status_channel_is_merged_without_touching_the_policy() {
        let root = TempRoot::new("status");
        ensure_state(&root).unwrap();
        let worker = Worker {
            name: "sandboxed".into(),
            harness: "claude".into(),
            task: "x".into(),
            dir: PathBuf::from("/tmp").into(),
            session: "mx-sandboxed".into(),
            created: 1,
            updated: 1,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: Some(vec!["message_parent".into()]),
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        save(&root, &worker).unwrap();
        write_status_channel(&root, "sandboxed", "done").unwrap();
        let mut workers = list(&root).unwrap();
        merge_status_channels_into(&root, &mut workers, true);
        let merged = find(&root, "sandboxed").unwrap().unwrap();
        assert_eq!(merged.status, "done".into());
        // The channel carries a status only: the policy in the record is not
        // something the worker can rewrite.
        assert_eq!(merged.mx_tools, Some(vec!["message_parent".into()]));
        assert!(!status_channel(&root, "sandboxed").exists());
    }

    #[test]
    fn merge_status_channels_into_applies_a_channel_once() {
        let root = TempRoot::new("statusmerge");
        ensure_state(&root).unwrap();
        let make = |name: &str| Worker {
            name: name.into(),
            harness: "claude".into(),
            task: "x".into(),
            dir: PathBuf::from("/tmp").into(),
            session: format!("mx-{name}").into(),
            created: 1,
            updated: 1,
            status: "waiting".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        save(&root, &make("alpha")).unwrap();
        save(&root, &make("beta")).unwrap();
        write_status_channel(&root, "alpha", "done").unwrap();
        let mut workers = list(&root).unwrap();
        assert_eq!(merge_status_channels_into(&root, &mut workers, true), 1);
        assert_eq!(find(&root, "alpha").unwrap().unwrap().status, "done".into());
        assert_eq!(
            find(&root, "beta").unwrap().unwrap().status,
            "waiting".into()
        );
        assert!(!status_channel(&root, "alpha").exists());
        // The channel was consumed: a second pass over a fresh listing is a
        // no-op, so a report is never applied twice.
        let mut again = list(&root).unwrap();
        assert_eq!(merge_status_channels_into(&root, &mut again, true), 0);
    }

    #[test]
    fn saves_from_two_threads_do_not_lose_records() {
        let root = TempRoot::new("regthread");
        std::fs::create_dir_all(&root).unwrap();
        let make = |n: usize| Worker {
            name: format!("w{n}").into(),
            harness: "omp".into(),
            task: "".into(),
            dir: root.to_path_buf().into(),
            session: format!("mx-w{n}").into(),
            created: 1,
            updated: 1,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        std::thread::scope(|scope| {
            for t in 0..4 {
                let root = &root;
                scope.spawn(move || {
                    for i in 0..10 {
                        save(root, &make(t * 10 + i)).unwrap();
                    }
                });
            }
        });
        assert_eq!(list(&root).unwrap().len(), 40);
    }

    #[test]
    fn update_rereads_under_lock_and_never_resurrects() {
        let root = TempRoot::new("regupdate");
        ensure_state(&root).unwrap();
        let make = |status: &str| Worker {
            name: "w".into(),
            harness: "omp".into(),
            task: "t".into(),
            dir: PathBuf::from("/tmp").into(),
            session: "mx-w".into(),
            created: 1,
            updated: 1,
            status: status.into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        // A stale snapshot (running) must not clobber a record a concurrent
        // writer already moved to a terminal state: the closure sees the live
        // status and declines.
        save(&root, &make("killed")).unwrap();
        let stale = make("running");
        let wrote = update(&root, &stale, |live| {
            if crate::worker::is_terminal_status(&live.status) {
                return false;
            }
            live.status = "error".into();
            true
        })
        .unwrap();
        assert!(wrote.is_none());
        assert_eq!(find(&root, "w").unwrap().unwrap().status, "killed".into());

        // A live, non-terminal record is mutated on the fresh copy and saved.
        save(&root, &make("running")).unwrap();
        let fresh = update(&root, &stale, |live| {
            live.status = "error".into();
            true
        })
        .unwrap()
        .unwrap();
        assert_eq!(fresh.status, "error".into());
        assert_eq!(find(&root, "w").unwrap().unwrap().status, "error".into());

        // A concurrent forget removes the record: update must not recreate it.
        remove(&root, "w").unwrap();
        let gone = update(&root, &stale, |live| {
            live.status = "error".into();
            true
        })
        .unwrap();
        assert!(gone.is_none());
        assert!(find(&root, "w").unwrap().is_none());

        // A respawn under the same name (different identity) is not ours to
        // write: update declines even though the name resolves.
        let mut respawned = make("running");
        respawned.created = 2;
        save(&root, &respawned).unwrap();
        let mismatched = update(&root, &stale, |live| {
            live.status = "error".into();
            true
        })
        .unwrap();
        assert!(mismatched.is_none());
        assert_eq!(find(&root, "w").unwrap().unwrap().status, "running".into());
    }

    #[test]
    fn tree_order_puts_children_under_their_parent() {
        let make = |name: &str, parent: &str| Worker {
            name: name.into(),
            harness: "omp".into(),
            task: "".into(),
            dir: PathBuf::from("/tmp").into(),
            session: format!("mx-{name}").into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "main".into(),
            parent: parent.into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        let agents = vec![
            make("lead", ""),
            make("other", ""),
            make("tests", "lead"),
            make("review", "tests"),
        ];
        let order = tree_order(&agents);
        let names: Vec<&str> = order.iter().map(|(i, _)| &*agents[*i].name).collect();
        assert_eq!(names, vec!["lead", "tests", "review", "other"]);
        assert_eq!(order[2].1, 2);
    }

    fn sample(name: &str, updated: u64) -> Worker {
        Worker {
            name: name.into(),
            harness: "omp".into(),
            task: format!("task for {}", name).into(),
            dir: PathBuf::from("/tmp").into(),
            session: format!("mx-{}", name).into(),
            created: 1,
            updated,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    /// Text bytes a record owns outside the struct itself.
    fn record_text(worker: &Worker) -> usize {
        let field = |text: &str| text.len();
        field(&worker.name)
            + field(&worker.harness)
            + field(&worker.task)
            + field(&worker.session)
            + field(&worker.status)
            + field(&worker.orchestrator)
            + field(&worker.parent)
            + field(&worker.socket)
            + field(&worker.objective)
            + worker.dir.as_os_str().len()
            + worker
                .prime_session_file
                .as_ref()
                .map(|path| path.as_os_str().len())
                .unwrap_or(0)
            + worker
                .prime_session_id
                .as_ref()
                .map(|id| id.len())
                .unwrap_or(0)
    }

    /// The dashboard holds two worker lists between refreshes, so the size of
    /// a record is paid twice. Boxed fields keep each one near 272 bytes
    /// instead of the 360 a `String`/`PathBuf` record cost: 176 kB less to
    /// keep at 2000 workers, and no `String` capacity to grow in place.
    ///
    /// Liveness is the exception: `health` (24, a `String` payload for the
    /// reason) and `last_output_secs` (16, `Option<u64>`) are presentation-only
    /// but still live in the record, so the budget moves to 320. The bounded
    /// turn-retry adds two more runtime-only scalars, `turn_failures` (`u32`)
    /// and `turn_retry_at` (`Option<u64>`), which push a record to 336; the
    /// budget moves to 344 to hold them. Boxing the liveness fields would mean
    /// `Option<Box<Health>>` plus a second "unknown" state at every call site;
    /// 64 bytes per record is 128 kB at the 2000-worker ceiling, the same order
    /// as the boxing above saved. The 1 MiB record read limit is untouched.
    #[test]
    fn a_record_stays_within_its_size_budget() {
        let worker = sample("alpha", 1);
        let struct_bytes = std::mem::size_of::<Worker>();
        let text_bytes = record_text(&worker);
        eprintln!(
            "record: {} bytes of struct, {} bytes of text",
            struct_bytes, text_bytes
        );
        assert!(
            struct_bytes <= 344,
            "a record grew to {} bytes of struct",
            struct_bytes
        );
        assert!(text_bytes < 64, "record text grew to {} bytes", text_bytes);
    }

    /// Resident bytes the record memo holds, for the size test below.
    fn memo_bytes() -> usize {
        RECORD_STAMPS.with(|memo| {
            let memo = memo.borrow();
            let mut total = (memo.entries.capacity() + memo.fresh.capacity())
                * std::mem::size_of::<Remembered>();
            for entry in memo.entries.iter().chain(memo.fresh.iter()) {
                total += entry.file.len() + entry.name.len();
            }
            total
        })
    }

    /// The memo is retained for the life of the refresh thread, so its size is
    /// a budget, not a detail: measured 192 kB for 2000 records, 96 bytes per
    /// record, after the switch from a `HashMap<PathBuf, _>` (577 kB) to a
    /// sorted `Vec` keyed by the directory and the file name. The ceiling is
    /// well under the old figure so a regression that reintroduces path keys
    /// or a bucket array fails here.
    #[test]
    fn the_record_memo_stays_within_its_budget() {
        let root = TempRoot::new("regmemo");
        ensure_state(&root).unwrap();
        for i in 0..2000 {
            save(&root, &sample(&format!("w{:04}", i), 1)).unwrap();
        }
        let cold = list_snapshot(&root, None).unwrap();
        assert_eq!(cold.workers.len(), 2000);
        let cold_bytes = memo_bytes();
        // A steady-state pass must not grow the memo.
        let warm = list_snapshot(&root, Some(cold)).unwrap();
        assert_eq!(warm.workers.len(), 2000);
        let warm_bytes = memo_bytes();
        eprintln!(
            "record memo: {} bytes for 2000 records ({} B/record)",
            warm_bytes,
            warm_bytes / 2000
        );
        assert_eq!(cold_bytes, warm_bytes, "a steady pass changed the memo");
        // The old shape (a HashMap keyed by PathBuf) measured 577 kB here.
        assert!(warm_bytes < 210_000, "memo grew to {} bytes", warm_bytes);
    }

    #[test]
    fn reused_records_match_a_cold_list() {
        let root = TempRoot::new("regreuse");
        ensure_state(&root).unwrap();
        for (i, name) in ["alpha", "beta", "gamma"].iter().enumerate() {
            let mut worker = sample(name, i as u64 + 1);
            worker.parent = if i == 2 { "alpha".into() } else { "".into() };
            save(&root, &worker).unwrap();
        }
        let cold = list_snapshot(&root, None).unwrap();
        // A second pass with the same list handed back must move the records,
        // not re-derive them: the outcome still has to be identical.
        let warm = list_snapshot(&root, Some(cold.clone())).unwrap();
        let key = |list: &[Worker]| {
            list.iter()
                .map(|w| (w.name.clone(), w.task.clone(), w.updated, w.parent.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(key(&cold.workers), key(&warm.workers));
        // And a third pass in the other direction (cold list again) still
        // agrees, which catches a memo that latched onto a stale name.
        let warm_again = list_snapshot(&root, Some(warm)).unwrap();
        assert_eq!(key(&cold.workers), key(&warm_again.workers));
    }

    #[test]
    fn a_changed_record_is_reread_when_reusing() {
        let root = TempRoot::new("regtouch");
        ensure_state(&root).unwrap();
        save(&root, &sample("alpha", 1)).unwrap();
        save(&root, &sample("beta", 1)).unwrap();
        let before = list_snapshot(&root, None).unwrap();
        let mut touched = sample("alpha", 2);
        touched.task = "rewritten".into();
        save(&root, &touched).unwrap();
        let after = list_snapshot(&root, Some(before)).unwrap();
        let alpha = after
            .workers
            .iter()
            .find(|w| w.name == "alpha".into())
            .unwrap();
        assert_eq!(alpha.task, "rewritten".into());
        assert_eq!(alpha.updated, 2);
    }

    #[test]
    fn a_deleted_record_leaves_the_list_and_the_memo() {
        let root = TempRoot::new("regdel");
        ensure_state(&root).unwrap();
        save(&root, &sample("alpha", 1)).unwrap();
        save(&root, &sample("beta", 1)).unwrap();
        let before = list_snapshot(&root, None).unwrap();
        remove(&root, "beta").unwrap();
        let after = list_snapshot(&root, Some(before.clone())).unwrap();
        assert_eq!(after.workers.len(), 1);
        assert_eq!(after.workers[0].name, "alpha".into());
        // Re-creating beta under a fresh inode must parse it rather than
        // resurrecting the record from a memo that outlived the file.
        save(&root, &sample("beta", 5)).unwrap();
        let again = list_snapshot(&root, Some(after)).unwrap();
        let beta = again
            .workers
            .iter()
            .find(|w| w.name == "beta".into())
            .unwrap();
        assert_eq!(beta.updated, 5);
    }

    #[test]
    fn a_record_stored_under_an_old_filename_is_reused() {
        let root = TempRoot::new("regoldname");
        ensure_state(&root).unwrap();
        // Records written by earlier versions used the bare name as the file
        // name; reuse keys on the record's name, not the file's.
        std::fs::write(
            workers_dir(&root).join("legacy-name.json"),
            to_json(&sample("odd name", 3)),
        )
        .unwrap();
        let before = list_snapshot(&root, None).unwrap();
        assert_eq!(before.workers[0].name, "odd name".into());
        let after = list_snapshot(&root, Some(before)).unwrap();
        assert_eq!(after.workers.len(), 1);
        assert_eq!(after.workers[0].name, "odd name".into());
        assert_eq!(after.workers[0].updated, 3);
    }

    #[test]
    fn workers_directory_wins_over_a_legacy_duplicate() {
        let root = TempRoot::new("regprec");
        ensure_state(&root).unwrap();
        let worker = Worker {
            name: "dup".into(),
            harness: "claude".into(),
            task: "x".into(),
            dir: PathBuf::from("/tmp").into(),
            session: "mx-dup".into(),
            created: 1,
            updated: 1,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        };
        save(&root, &worker).unwrap();
        // A legacy copy with the same canonical filename and a much newer
        // timestamp must not shadow the workers/ record.
        let legacy = legacy_agents_dir(&root);
        std::fs::create_dir_all(&legacy).unwrap();
        let mut stale = worker.clone();
        stale.updated = worker.updated + 100;
        std::fs::write(
            legacy.join(format!("{}.json", file_stem(&worker.name))),
            to_json(&stale),
        )
        .unwrap();
        let listed = list(&root).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].updated, 1);
        let found = find(&root, "dup").unwrap().unwrap();
        assert_eq!(found.updated, 1);
    }

    #[test]
    fn a_list_older_than_the_parse_does_not_revive_a_stale_record() {
        let root = TempRoot::new("regstale");
        ensure_state(&root).unwrap();
        save(&root, &sample("alpha", 1)).unwrap();
        let old = list_snapshot(&root, None).unwrap();

        let mut done = sample("alpha", 2);
        done.status = "done".into();
        save(&root, &done).unwrap();
        let mid = list_snapshot(&root, Some(old.clone())).unwrap();
        assert_eq!(mid.workers[0].status, "done".into());

        // The dashboard applied `old` (one pass behind), so the next refresh
        // hands `old` back even though the memo parsed the file during `mid`.
        // Reusing the caller's record here would show `running` again and make
        // the word oscillate once a second with nothing changing on disk.
        let after = list_snapshot(&root, Some(old)).unwrap();
        assert_eq!(after.workers[0].status, "done".into());
    }

    #[test]
    fn a_filtered_merge_leaves_other_workers_channels_alone() {
        let root = TempRoot::new("regpartial");
        ensure_state(&root).unwrap();
        save(&root, &sample("alpha", 1)).unwrap();
        save(&root, &sample("beta", 1)).unwrap();
        write_status_channel(&root, "beta", "done").unwrap();

        let mut only_alpha: Vec<Worker> = list(&root)
            .unwrap()
            .into_iter()
            .filter(|w| &*w.name == "alpha")
            .collect();
        assert_eq!(merge_status_channels_into(&root, &mut only_alpha, false), 0);
        // beta was not in the slice: its report must survive for the pass that
        // does hold it, and the record must not have been touched.
        assert!(status_channel(&root, "beta").exists());
        assert_eq!(
            find(&root, "beta").unwrap().unwrap().status,
            "running".into()
        );

        // A full listing owns the whole status directory and may drop a
        // channel whose record is gone.
        merge_status_channels_into(&root, &mut only_alpha, true);
        assert!(!status_channel(&root, "beta").exists());
    }
}

#[cfg(test)]
mod escaping_tests {
    use super::json_string;

    #[test]
    fn json_string_escapes_c1_controls() {
        let out = json_string("ok\u{9b}2J\u{9d}");
        assert!(!out.contains('\u{9b}'), "raw CSI survived: {out:?}");
        assert!(out.contains("\\u009b"), "{out}");
        assert!(out.contains("\\u009d"), "{out}");
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    fn record(name: &str) -> Worker {
        Worker {
            name: name.into(),
            harness: "claude".into(),
            task: String::new().into(),
            dir: Path::new("/tmp").into(),
            session: format!("mx-{name}").into(),
            created: 1,
            updated: 1,
            status: "running".into(),
            orchestrator: String::new().into(),
            parent: String::new().into(),
            depth: 0,
            socket: String::new().into(),
            prime_session_file: None,
            prime_session_id: None,
            mx_tools: None,
            model: String::new().into(),
            objective: String::new().into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    #[test]
    fn a_symlinked_channel_is_replaced_and_never_written_through() {
        let root = crate::util::TempRoot::new("status-symlink");
        let dir = project_state_dir(&root).join("status");
        fs::create_dir_all(&dir).unwrap();
        let target = root.join("target");
        fs::write(&target, "keep me").unwrap();
        let channel = status_channel(&root, "alpha");
        std::os::unix::fs::symlink(&target, &channel).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me");
        write_status_channel(&root, "alpha", "done").unwrap();
        assert_eq!(
            fs::read_to_string(&channel).unwrap().lines().next(),
            Some("done")
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me");
    }

    #[test]
    fn a_symlinked_channel_is_not_merged() {
        let root = crate::util::TempRoot::new("status-merge");
        let dir = project_state_dir(&root).join("status");
        fs::create_dir_all(&dir).unwrap();
        let host = root.join("host");
        fs::write(&host, "done\n1\n").unwrap();
        let channel = status_channel(&root, "alpha");
        std::os::unix::fs::symlink(&host, &channel).unwrap();
        let mut workers = vec![record("alpha")];
        assert_eq!(merge_status_channels_into(&root, &mut workers, true), 0);
        assert_eq!(&*workers[0].status, "running");
        assert!(!channel.exists());
    }

}
