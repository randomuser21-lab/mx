//! The refresh helper thread and the one read it does off the draw path: the
//! last `kind="result"` line of a worker's outbox.
//!
//! The registry scan and the tmux sweep take tens of milliseconds, so they run
//! here rather than on the draw loop; the loop keeps drawing whatever it
//! already has until an answer arrives.

use super::{refresh_statuses, LoopState};
use crate::config::Config;
use crate::log;
use crate::registry;
use crate::tui::{self, App};
use crate::util::now_secs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What the UI asks the helper thread to do.
enum Msg {
    /// Re-read the registry and sweep tmux.
    Pass,
}

/// What the helper sends back.
enum Outcome {
    Pass(Result<tui::Refresh, String>),
}

/// One worker's latest structured result, as the SELECTED dashboard row shows
/// it: a status glyph plus a clipped one-line summary and artifact pointer.
///
/// Produced by the refresh thread only (see [`RefreshThread::start`]), so the
/// draw path never touches the filesystem, and clipped there, so it never
/// measures or trims. Every field is small and `Clone`, so absorbing a pass
/// allocates only for a worker whose result actually changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResultHead {
    pub ok: bool,
    pub summary: Box<str>,
    pub artifact: Box<str>,
}

/// Cap on the bytes one result read touches: the last 4 KiB of an outbox is
/// several hundred records, so a pass never walks a worker's history for this.
const RESULT_TAIL_CAP: u64 = 4 << 10;
/// Column budget for the summary and the artifact pointer on the row sub-line.
const RESULT_SUMMARY_COLS: usize = 80;
const RESULT_ARTIFACT_COLS: usize = 40;

/// `O_NOFOLLOW` for Linux (asm-generic and x86 value, `00400000`), the same
/// spelling as `registry::status_channel`'s reader: the crate stays
/// zero-dependency (no `libc`).
#[cfg(unix)]
const O_NOFOLLOW: i32 = 0o400_000;
/// `O_NONBLOCK` for Linux (asm-generic value, `0004000`): opening a FIFO for
/// reading normally blocks until a writer appears; with this flag the open
/// returns at once and the `fstat` in the caller refuses the non-regular file.
/// On a regular file the flag has no effect on reads.
#[cfg(unix)]
const O_NONBLOCK: i32 = 0o40_00;

/// Open an outbox for reading without following a final-component symlink and
/// without blocking on a FIFO swap. `O_NOFOLLOW` makes a planted symlink fail
/// with `ELOOP`; `O_NONBLOCK` makes a planted FIFO open return immediately so
/// the caller's `fstat` can refuse it instead of parking the refresh thread.
#[cfg(unix)]
fn open_outbox(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
        .ok()
}

#[cfg(not(unix))]
fn open_outbox(path: &Path) -> Option<std::fs::File> {
    std::fs::File::open(path).ok()
}

/// Read the last `kind="result"` line of `path` without walking the file.
///
/// The caller has already established that the outbox grew this pass, so this
/// runs at most once per worker per pass that appended a line, and never on an
/// idle pass. A tail that does not parse yields `None`: a worker mx does not
/// own, or a record it cannot read, must never block or clear the row.
fn read_result_head(path: &Path) -> Option<ResultHead> {
    use std::fs;
    use std::io::Read as _;
    use std::io::Seek as _;
    use std::io::SeekFrom;
    // A worker controls its own outbox. If it swapped OUTBOX.jsonl for a FIFO
    // (or a symlink to /dev/zero) between the scan and this read, opening it
    // would block the refresh thread forever. Only the regular file mx's own
    // writer appends to is read. The pre-check is only a fast reject: the
    // authoritative checks are on the opened descriptor below (DB-09), so a
    // swap between the check and the open cannot redirect or block the read.
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut file = open_outbox(path)?;
    // `fstat` on the descriptor just opened: refuse anything that is not the
    // regular file the check above saw, and bound the read by THIS length, so
    // a racing replacement (different size, or grown without bound) cannot
    // extend the tail past `RESULT_TAIL_CAP`.
    let opened_meta = file.metadata().ok()?;
    if !opened_meta.is_file() {
        return None;
    }
    let len = opened_meta.len();
    let start = len.saturating_sub(RESULT_TAIL_CAP);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::with_capacity((len - start) as usize);
    file.take(len - start).read_to_end(&mut tail).ok()?;
    // A tail that begins mid-record would parse as garbage; drop that first
    // fragment unless the read reached the head of the file.
    let text = match tail.iter().position(|b| *b == b'\n') {
        Some(i) if start > 0 => &tail[i + 1..],
        _ => &tail[..],
    };
    let text = String::from_utf8_lossy(text);
    for line in text.lines().rev() {
        let Ok(registry::Json::Object(fields)) = registry::Json::parse(line) else {
            continue;
        };
        let field = |key: &str| {
            fields
                .iter()
                .find(|(k, _)| k == key)
                .and_then(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        if field("kind") != "result" {
            continue;
        }
        // `ok` is written as a JSON bool, not a string.
        let ok = fields
            .iter()
            .find(|(k, _)| k == "ok")
            .and_then(|(_, v)| v.as_bool())
            .unwrap_or(false);
        // --artifact is repeatable: keep every pointer, joined, so the row
        // reflects all of them before the column clip trims the tail. This is
        // the same single read pass, so it adds no per-frame IO.
        let artifact = fields
            .iter()
            .find(|(k, _)| k == "artifact")
            .and_then(|(_, v)| v.as_array_strings())
            .map_or_default(|paths| paths.join(", "));
        return Some(ResultHead {
            ok,
            summary: crate::util::clip(field("summary"), RESULT_SUMMARY_COLS).into_boxed_str(),
            artifact: crate::util::clip(&artifact, RESULT_ARTIFACT_COLS).into_boxed_str(),
        });
    }
    None
}

/// How long a refresh pass may stay in flight before the watchdog
/// (DB-01) declares it wedged, logs it, and relaunches a pass. A pass is
/// tens of milliseconds of scan plus one tmux sweep; ten seconds is two
/// orders of magnitude past a healthy pass and still short enough that a
/// wedged thread does not freeze the list for a whole idle period.
const REFRESH_WATCHDOG: Duration = Duration::from_secs(10);

/// Minimum gap between two respawns of a dead refresh thread (DB-02). A
/// helper that panics on startup must not be respawned every tick; after
/// the cooldown the next detection gets one more try.
const RESPAWN_COOLDOWN: Duration = Duration::from_secs(5);

/// How a drain of the result channel ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainEnd {
    /// The channel is currently empty; the helper may still be alive.
    Empty,
    /// Every sender is gone: the helper thread has stopped. Any outcome
    /// queued before the senders dropped has already been delivered to
    /// `on_outcome` by the time this is returned.
    Disconnected,
}

/// Drain every outcome currently on `rx`, in order, through the ONE loop
/// that ever reads the channel (DB-01). `Ok` applies the outcome, `Empty`
/// ends the drain, `Disconnected` ends it after every queued outcome has
/// been applied. There is deliberately no second probe `try_recv` after
/// this loop: the old post-loop check consumed (and threw away) an outcome
/// that arrived between the loop exiting on `Empty` and the check, leaving
/// `refreshing` set forever and the single-flight gate closed.
fn drain_outcomes<F>(rx: &std::sync::mpsc::Receiver<Outcome>, on_outcome: &mut F) -> DrainEnd
where
    F: FnMut(Outcome),
{
    loop {
        match rx.try_recv() {
            Ok(outcome) => on_outcome(outcome),
            Err(std::sync::mpsc::TryRecvError::Empty) => return DrainEnd::Empty,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return DrainEnd::Disconnected,
        }
    }
}

/// Whether a refresh pass has been in flight at least `REFRESH_WATCHDOG`.
fn watchdog_due(refreshing: bool, since: Option<Instant>, now: Instant) -> bool {
    refreshing
        && since.is_some_and(|started| now.duration_since(started) >= REFRESH_WATCHDOG)
}

/// Whether a dead helper may be respawned at `now`: never respawned before,
/// or the cooldown since the last respawn has elapsed (equality counts, so
/// the boundary tick is not starved by the throttle that read it).
fn respawn_due(last_respawn: Option<Instant>, now: Instant) -> bool {
    last_respawn.is_none_or(|last| now.duration_since(last) >= RESPAWN_COOLDOWN)
}

/// Merge a pass's fresh result heads (DB-03) into the retained ones. A head
/// is kept for every worker still in the live list, so a pass whose outbox
/// did not grow this time does not blank the selected row's result line;
/// heads for workers no longer listed are dropped, and a fresh head always
/// wins over the retained one for its worker.
fn merge_results(
    mut retained: std::collections::HashMap<String, ResultHead>,
    live: &std::collections::HashSet<&str>,
    incoming: Vec<(String, ResultHead)>,
) -> std::collections::HashMap<String, ResultHead> {
    retained.retain(|name, _| live.contains(name.as_str()));
    retained.extend(incoming);
    retained
}

/// Whether two worker lists are, for everything the dashboard draws and
/// filters by, the same list (DB-07). The old predicate compared only
/// `name`/`status`/`updated`, so a pass that changed only a worker's
/// `task` (its row sub-line and filter text), harness, parent guides or
/// objective still counted as idle and the refresh cadence backed off
/// to 10 s / 30 s around a visibly changed screen. Fields that move on
/// every pass by construction (the pane-output age) are deliberately
/// absent: comparing them would never let the cadence back off at all.
///
/// `health` and `idle` are compared because the row draws both — as a
/// ` · stalled` / ` · error` suffix and a ` · idle` marker — and both are
/// derived from the pane sweep on every pass, so a flip between two
/// passes is exactly the kind of change that must repaint. Their
/// underlying input, the raw pane `window_activity` stamp, is not
/// compared and no longer stored: it moves on every byte a harness
/// writes, which would reset the idle backoff forever for a worker that
/// is merely talking to nobody visible.
fn workers_unchanged(
    old: &[crate::registry::Worker],
    new: &[crate::registry::Worker],
) -> bool {
    old.len() == new.len()
        && old.iter().zip(new.iter()).all(|(a, b)| {
            a.name == b.name
                && a.status == b.status
                && a.updated == b.updated
                // Both are drawn on the row — `idle` relabels the status
                // `waiting` and adds `· idle`, `health` adds `· stalled` /
                // `· error` — so leaving them out called a visible change idle.
                && a.idle == b.idle
                && a.health == b.health
                && a.task == b.task
                && a.harness == b.harness
                && a.parent == b.parent
                && a.objective == b.objective
        })
}

/// Whether a pass's channel counts match what the dashboard already
/// shows (DB-07): the unread badge is `feed - seen` at paint time, so a
/// count that moved is a visible change even when every record field
/// stayed put. `grew` is transient; `lines` is the figure on screen.
fn feed_unchanged(
    shown: &std::collections::HashMap<String, u64>,
    feed: &[crate::feed::Feed],
) -> bool {
    shown.len() == feed.len()
        && feed
            .iter()
            .all(|entry| shown.get(&*entry.name) == Some(&entry.lines))
}

/// Whether merging `incoming` would change the retained result heads
/// (DB-07): a head dropped because its worker left the live list, or an
/// incoming head that is new or different. An incoming head identical
/// to the retained one is not a change.
fn results_changed(
    retained: &std::collections::HashMap<String, ResultHead>,
    live: &std::collections::HashSet<&str>,
    incoming: &[(String, ResultHead)],
) -> bool {
    retained.keys().any(|name| !live.contains(name.as_str()))
        || incoming
            .iter()
            .any(|(name, head)| retained.get(name) != Some(head))
}

/// Spawn one refresh helper thread and its channels. Extracted from
/// `RefreshThread::start` so a dead helper can be replaced by the same
/// construction (DB-02) instead of only ever being spawned once.
fn spawn_helper(
    root: PathBuf,
    cfg: Config,
) -> (
    std::sync::mpsc::Sender<Msg>,
    std::sync::mpsc::SyncSender<registry::Listing>,
    std::sync::mpsc::Receiver<Outcome>,
    std::thread::JoinHandle<()>,
) {
    // The registry scan and the tmux sweep take tens of milliseconds and used
    // to run inline, stalling input and painting while they did. A helper
    // thread owns them now: the dashboard asks for a refresh and keeps drawing
    // whatever it already has until the answer arrives.
    //
    // One arena, taken before that thread exists: the parse scratch is the only
    // reason a second arena would ever hold pages, and limiting it here keeps
    // the resident set at the single-threaded figure.
    crate::util::limit_malloc_arenas();
    let (request_tx, request_rx) = std::sync::mpsc::channel::<Msg>();
    // The dashboard hands its previous list back after swapping in a new one,
    // so the next pass can move the records nobody touched instead of reading
    // and parsing them again. The channel is bounded and drained with
    // `try_send`: a stale list is worthless, never a reason to block the UI.
    //
    // The cost is resident memory, and measured: between two refreshes two
    // full record lists are alive, which at 2000 workers is about 1 MB of
    // struct bytes, plus the 192 kB stat memo it feeds in registry.rs. The
    // memo and the boxed record text saved more than the second list costs:
    // measured against a dashboard without any of it (main), this one sits
    // 0.5-1.2 MB lower at 1000 and 2000 records despite the extra list. What
    // it buys is a steady-state pass that parses zero records.
    let (recycle_tx, recycle_rx) = std::sync::mpsc::sync_channel::<registry::Listing>(1);
    let (result_tx, result_rx) = std::sync::mpsc::channel::<Outcome>();
    let handle = std::thread::spawn(move || {
        let mut previous: Option<registry::Listing> = None;
        // Line counts memo, kept here so a pass stats each channel and
        // reads only the bytes appended since the previous one.
        let mut counter = crate::feed::Counter::default();
        while request_rx.recv().is_ok() {
            // Keep only the newest handed-back list; anything older is
            // already superseded.
            while let Ok(list) = recycle_rx.try_recv() {
                previous = Some(list);
            }
            // The parse scratch for a large registry would otherwise stay
            // resident in this thread's malloc arena between passes.
            let snapshot = registry::list_snapshot(&root, previous.take());
            // Only a pass that parsed or dropped a record can have grown
            // this thread's heap. A steady pass moves the records across
            // and allocates nothing, so `malloc_trim` on it would walk
            // every arena and hand back pages the very next pass re-faults:
            // work with a resident-set cost and no resident-set gain.
            let steady = matches!(&snapshot, Ok(listing) if listing.steady);
            if !steady {
                crate::util::release_free_memory();
            }
            let outcome = snapshot.map(|mut listing| {
                    let warning =
                        refresh_statuses(&root, Some(&cfg), &mut listing.workers, true);
                    let feed = counter.scan(&root, &listing.workers);
                    // The one read that is not a count: the last
                    // `kind="result"` line of each outbox that grew this
                    // pass, capped at 4 KiB. Growth comes from the
                    // counts the scan just took (`Feed::grew`), so an
                    // idle pass reads nothing and pays no syscall beyond
                    // the stats. The feed is built in worker order, so
                    // the zip pairs each worker with its own entry in
                    // one pass instead of a scan per worker.
                    let results = listing
                        .workers
                        .iter()
                        .zip(feed.iter())
                        .filter(|(_, entry)| entry.grew)
                        .filter_map(|(worker, _)| {
                            read_result_head(&crate::inbox::outbox_path(worker))
                                .map(|head| (worker.name.to_string(), head))
                        })
                        .collect();
                    tui::Refresh {
                        pass: listing.pass,
                        workers: listing.workers,
                        warning,
                        feed,
                        results,
                    }
                });
            if result_tx.send(Outcome::Pass(outcome)).is_err() {
                break;
            }
            // No coalescing drain of `request_rx` here (DB-01): the old
            // post-send loop discarded queued requests, and a discarded
            // request could be the watchdog's relaunch. The UI is
            // single-flight, so at most a handful of `Pass` messages can
            // queue; each one runs a pass and answers in order, and the
            // drain on the UI side applies them in order.
        }
    });
    (request_tx, recycle_tx, result_rx, handle)
}

/// The mutable half of `RefreshThread`, behind a mutex so `drain` and
/// `maybe_request` keep their `&self` signatures while a dead helper's
/// channels can be swapped for a respawn's (DB-02). Only the UI thread
/// ever takes this lock, and only for non-blocking channel operations,
/// pointer swaps, and the in-memory application of outcomes already
/// received, so the draw loop cannot stall on contention; the helper
/// thread never touches it (respawn joins the dead helper under the lock
/// without the helper needing it).
struct RefreshInner {
    request_tx: Option<std::sync::mpsc::Sender<Msg>>,
    recycle_tx: Option<std::sync::mpsc::SyncSender<registry::Listing>>,
    result_rx: std::sync::mpsc::Receiver<Outcome>,
    handle: Option<std::thread::JoinHandle<()>>,
    /// Retained so a dead helper can be respawned once (DB-02). `None` only
    /// in tests that build the inner by hand and never respawn.
    root: Option<PathBuf>,
    cfg: Option<Config>,
    last_respawn: Option<Instant>,
    /// When the in-flight pass was requested; the watchdog's clock (DB-01).
    refreshing_since: Option<Instant>,
}

/// Replace a dead helper's channels and handle with a fresh spawn. The
/// caller holds the inner lock and has checked `respawn_due`. Joining the
/// old handle cannot block for long: this is only called once the channel
/// reports the helper gone (its receivers/senders dropped at thread exit).
fn respawn_locked(inner: &mut RefreshInner) -> bool {
    let (Some(root), Some(cfg)) = (inner.root.clone(), inner.cfg.clone()) else {
        return false;
    };
    let (request_tx, recycle_tx, result_rx, handle) = spawn_helper(root, cfg);
    inner.request_tx = Some(request_tx);
    inner.recycle_tx = Some(recycle_tx);
    inner.result_rx = result_rx;
    let old = inner.handle.replace(handle);
    inner.last_respawn = Some(Instant::now());
    inner.refreshing_since = None;
    if let Some(old) = old {
        let _ = old.join();
    }
    true
}

fn try_send_pass(inner: &RefreshInner) -> bool {
    inner
        .request_tx
        .as_ref()
        .is_some_and(|tx| tx.send(Msg::Pass).is_ok())
}

/// The refresh helper: one thread that owns the registry scan and the tmux
/// sweep, so the draw loop never blocks on either of them.
pub(super) struct RefreshThread {
    inner: std::sync::Mutex<RefreshInner>,
}

impl RefreshThread {
    pub(super) fn start(root: PathBuf, cfg: Config) -> Self {
        let (request_tx, recycle_tx, result_rx, handle) =
            spawn_helper(root.clone(), cfg.clone());
        Self {
            inner: std::sync::Mutex::new(RefreshInner {
                request_tx: Some(request_tx),
                recycle_tx: Some(recycle_tx),
                result_rx,
                handle: Some(handle),
                root: Some(root),
                cfg: Some(cfg),
                last_respawn: None,
                refreshing_since: None,
            }),
        }
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, RefreshInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Ask for a pass if the period elapsed and none is already in flight.
    /// A failed send means the helper thread is gone (its receiver was
    /// dropped at exit): respawn it once, respecting the cooldown, and
    /// retry the send on the fresh channel instead of failing forever
    /// (DB-02).
    pub(super) fn maybe_request(&self, tick: &mut LoopState) {
        if tick.refreshing || tick.last_refresh.elapsed() < tick.refresh_period() {
            return;
        }
        let sent = {
            let mut inner = self.lock_inner();
            let mut sent = try_send_pass(&inner);
            if !sent
                && respawn_due(inner.last_respawn, Instant::now())
                && respawn_locked(&mut inner)
            {
                sent = try_send_pass(&inner);
            }
            inner.refreshing_since = if sent { Some(Instant::now()) } else { None };
            sent
        };
        if sent {
            tick.refreshing = true;
            // A fresh pass is in flight: the next dead-thread report, if any,
            // is a new incident worth logging.
            tick.refresh_failed_logged = false;
        } else if !tick.refresh_failed_logged {
            log::error("dashboard refresh", "refresh thread stopped unexpectedly");
            tick.refresh_failed_logged = true;
        }
        tick.last_refresh = Instant::now();
    }

    /// Apply every answer waiting on the channel, through the single drain
    /// loop (`drain_outcomes`). A disconnected channel means the helper
    /// stopped: log it once, clear `refreshing`, and respawn once subject
    /// to the cooldown (DB-02) so the list does not stay frozen until mx
    /// itself is restarted. Afterwards, if a pass has been in flight past
    /// the watchdog bound, clear the gate and backdate the refresh timer
    /// so `maybe_request` relaunches a pass on this same tick (DB-01).
    pub(super) fn drain(&self, app: &mut App, tick: &mut LoopState) {
        {
            let mut inner = self.lock_inner();
            let recycle = inner.recycle_tx.clone();
            let mut apply = |outcome: Outcome| {
                // Only a real change repaints (DB-07): an unchanged pass
                // leaves `dirty` alone instead of forcing a full recompose
                // every 2 s around an idle screen. A warning or an error
                // toasts, which is a change.
                let mut outcome_dirty = false;
                match outcome {
                    Outcome::Pass(outcome) => {
                        // A pass means no pass is in flight any more.
                        tick.refreshing = false;
                        match outcome {
                            Ok(refresh) => {
                                if let Some(warning) = refresh.warning {
                                    log::warning("dashboard", &warning);
                                    app.toast = Some((warning, now_secs()));
                                    outcome_dirty = true;
                                }
                                // Selection by identity (DB-07): remember
                                // WHICH worker is selected before the swap,
                                // so a refresh that reorders or inserts
                                // rows does not silently move the cursor
                                // onto a different worker. `selected` stays
                                // an index into `workers`; it is re-derived
                                // from the name after the swap.
                                let selected_name: Option<Box<str>> =
                                    app.workers.get(app.selected).map(|w| w.name.clone());
                                // Hand the outgoing list to the refresher: it reuses
                                // every record whose file it has not touched, so a
                                // steady-state refresh allocates no worker strings.
                                let old = std::mem::replace(&mut app.workers, refresh.workers);
                                // Judged before the handoff below moves `old` into
                                // the recycle channel, and before `feed` /
                                // `results` are absorbed below: a pass that
                                // changed nothing the dashboard draws —
                                // records (incl. task, health, idle),
                                // channel counts or result heads — is one
                                // more reason to believe the screen is idle
                                // (DB-07). Judging only the records backed the
                                // cadence off around a changed badge or
                                // result line.
                                let unchanged = workers_unchanged(&old, &app.workers)
                                    && feed_unchanged(&app.feed, &refresh.feed);
                                if !old.is_empty() {
                                    if let Some(recycle) = recycle.as_ref() {
                                        let _ = recycle.try_send(registry::Listing {
                                            pass: tick.held_pass,
                                            // The dashboard's own list carries no
                                            // steadiness claim: the refresher must
                                            // re-check it rather than trust a
                                            // recycled flag.
                                            steady: false,
                                            workers: old,
                                        });
                                    }
                                }
                                tick.held_pass = refresh.pass;
                                if let Some(name) = selected_name.as_deref() {
                                    if let Some(pos) =
                                        app.workers.iter().position(|w| &*w.name == name)
                                    {
                                        app.selected = pos;
                                    }
                                }
                                // Counts arrive with the list they describe: a
                                // badge is a subtraction between these two maps,
                                // done at paint time, so nothing here touches the
                                // filesystem.
                                tui::absorb_feed(app, &refresh.feed);
                                // The list changed generation: rebuild the memoized
                                // tree index and objective count once here, so every
                                // compose until the next pass reuses them.
                                tui::rebuild_tree_cache(app);
                                // The selected row's result line: one lookup per
                                // frame, no filesystem access on the draw path.
                                // Merge, do not replace (DB-03): a head read in an
                                // earlier pass survives passes in which its outbox
                                // did not grow; only heads whose worker left the
                                // live list are dropped.
                                let live: std::collections::HashSet<&str> =
                                    app.workers.iter().map(|w| &*w.name).collect();
                                let heads_changed =
                                    results_changed(&app.results, &live, &refresh.results);
                                app.results = merge_results(
                                    std::mem::take(&mut app.results),
                                    &live,
                                    refresh.results,
                                );
                                let unchanged = unchanged && !heads_changed;
                                // The first change snaps the cadence back to the
                                // 2 s figure.
                                tick.idle_passes = if unchanged {
                                    tick.idle_passes.saturating_add(1)
                                } else {
                                    0
                                };
                                outcome_dirty |= !unchanged;
                            }
                            Err(e) => {
                                log::error("dashboard refresh", &e);
                                app.toast = Some((e, now_secs()));
                                outcome_dirty = true;
                            }
                        }
                    }
                }
                if outcome_dirty {
                    tick.dirty = true;
                }
            };
            let end = drain_outcomes(&inner.result_rx, &mut apply);
            drop(apply);
            // No outcome landed: keep the watchdog clock as it is.
            if !tick.refreshing {
                inner.refreshing_since = None;
            }
            if matches!(end, DrainEnd::Disconnected) {
                if !tick.refresh_failed_logged {
                    log::error("dashboard refresh", "refresh thread stopped unexpectedly");
                    tick.refresh_failed_logged = true;
                }
                tick.refreshing = false;
                inner.refreshing_since = None;
                if respawn_due(inner.last_respawn, Instant::now()) {
                    let _ = respawn_locked(&mut inner);
                }
            }
        }
        // Watchdog (DB-01): a pass in flight past the bound is relaunched.
        // Checked after the drain, so an outcome that arrived just past the
        // bound clears `refreshing` first and never trips it spuriously.
        let overdue = {
            let mut inner = self.lock_inner();
            let due = watchdog_due(tick.refreshing, inner.refreshing_since, Instant::now());
            if due {
                inner.refreshing_since = None;
            }
            due
        };
        if overdue {
            if !tick.refresh_failed_logged {
                log::error(
                    "dashboard refresh",
                    "refresh pass exceeded its time bound; relaunching",
                );
                tick.refresh_failed_logged = true;
            }
            tick.refreshing = false;
            // Backdate by one period so `maybe_request` on this tick passes
            // its elapsed gate and relaunches at once, instead of waiting
            // out another (possibly backed-off idle) period.
            tick.last_refresh = Instant::now()
                .checked_sub(tick.refresh_period())
                .unwrap_or_else(Instant::now);
            tick.dirty = true;
        }
    }
}

impl Drop for RefreshThread {
    fn drop(&mut self) {
        // Drop the senders *before* joining: the helper's `recv()` only ends
        // when every `request_tx` clone is gone, and the fields are not dropped
        // until after `drop()` returns. Joining first deadlocked the dashboard
        // on quit — the thread slept in `recv()` while the UI slept in `join()`,
        // so `q` froze instead of leaving.
        let (request_tx, recycle_tx, handle) = {
            let mut inner = self.lock_inner();
            (
                inner.request_tx.take(),
                inner.recycle_tx.take(),
                inner.handle.take(),
            )
        };
        drop(request_tx);
        drop(recycle_tx);
        if let Some(handle) = handle {
            if let Err(e) = handle.join() {
                log::error(
                    "dashboard refresh",
                    &format!("refresh thread panicked: {e:?}"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Temp dir helper, same pattern as src/log.rs:257.
    fn temp_dir(tag: &str) -> crate::util::TempRoot {
        crate::util::TempRoot::new(&format!("dash-{tag}"))
    }

    // Build one result line exactly as `submit-result` writes it.
    fn result(ok: bool, summary: &str, artifact: &[String]) -> String {
        crate::inbox::result_line(&crate::inbox::ResultLine {
            ok,
            status: if ok { "done" } else { "error" },
            summary,
            files: &[],
            blocked: "",
            artifact,
        })
    }

    #[test]
    fn selects_the_last_result_line() {
        // SELECTION: the last `kind:"result"` line wins; earlier ones and
        // non-result lines are ignored, and `ok` comes from the selected line.
        let dir = temp_dir("select");
        let path = dir.join("OUTBOX.jsonl");
        let mut buf = String::new();
        buf.push_str("{\"kind\":\"message\",\"text\":\"hi\"}\n");
        buf.push_str(&result(true, "first", &[]));
        buf.push('\n');
        buf.push_str(&result(false, "second", &[]));
        buf.push('\n');
        std::fs::write(&path, buf).unwrap();

        let h = read_result_head(&path).unwrap();
        assert_eq!(h.summary.as_ref(), "second");
        assert!(!h.ok);
    }

    #[test]
    fn ignores_a_result_older_than_the_tail_cap() {
        // CAP: a result before the last RESULT_TAIL_CAP bytes is not seen; a
        // fresh result within the window is (the cap is a window, not a miss).
        let dir = temp_dir("cap");
        let path = dir.join("OUTBOX.jsonl");
        let mut buf = String::new();
        buf.push_str(&result(true, "old", &[]));
        buf.push('\n');
        // More than 4 KiB of filler after the result, so it falls out of the
        // tail window read_result_head inspects.
        let filler_line = format!("{{\"kind\":\"message\",\"text\":\"{}\"}}\n", "x".repeat(80));
        while buf.len() < RESULT_TAIL_CAP as usize + 1024 {
            buf.push_str(&filler_line);
        }
        std::fs::write(&path, &buf).unwrap();
        assert!(read_result_head(&path).is_none());

        // Positive control: a lone recent result is seen.
        let fresh = dir.join("FRESH.jsonl");
        std::fs::write(&fresh, format!("{}\n", result(true, "fresh", &[]))).unwrap();
        let h = read_result_head(&fresh).unwrap();
        assert_eq!(h.summary.as_ref(), "fresh");
    }

    #[test]
    fn clips_summary_and_artifact_to_their_column_budgets() {
        // CLIPPING: summary and artifact are each clipped to their column
        // budget, never wider.
        let dir = temp_dir("clip");
        let path = dir.join("OUTBOX.jsonl");
        let summary = "a".repeat(200);
        let artifact = vec!["b".repeat(100)];
        std::fs::write(&path, format!("{}\n", result(true, &summary, &artifact))).unwrap();

        let h = read_result_head(&path).unwrap();
        assert_eq!(h.summary.chars().count(), RESULT_SUMMARY_COLS);
        assert_eq!(h.artifact.chars().count(), RESULT_ARTIFACT_COLS);
    }
    fn head(summary: &str) -> ResultHead {
        ResultHead {
            ok: true,
            summary: summary.into(),
            artifact: "".into(),
        }
    }

    fn pass_outcome(workers: Vec<crate::registry::Worker>, results: Vec<(String, ResultHead)>) -> Outcome {
        Outcome::Pass(Ok(tui::Refresh {
            pass: 1,
            workers,
            warning: None,
            feed: Vec::new(),
            results,
        }))
    }

    fn worker_named(name: &str) -> crate::registry::Worker {
        crate::registry::Worker {
            incarnation: "".into(),
            name: name.into(),
            harness: "omp".into(),
            task: "task".into(),
            dir: std::path::PathBuf::from("/tmp/project").into(),
            session: format!("mx-{name}").into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "".into(),
            parent: "".into(),
            depth: 0,
            socket: "".into(),
            model: "".into(),
            objective: "".into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    fn test_app(workers: Vec<crate::registry::Worker>) -> App {
        App {
            root: std::path::PathBuf::from("/tmp/project"),
            cfg: Config::default(),
            workers,
            selected: 0,
            screen: crate::tui::Screen::Browse,
            toast: None,
            orchestrator: String::new(),
            quit: false,
            size: (100, 30),
            filter: crate::tui::Field::new(""),
            filtering: false,
            log: Vec::new(),
            log_scroll: 0,
            feed: std::collections::HashMap::new(),
            seen: std::collections::HashMap::new(),
            results: std::collections::HashMap::new(),
            input: false,
            tree: crate::tui::TreeIndex::default(),
            objective_count: 0,
        }
    }

    /// A `RefreshThread` on hand-built channels: no helper thread, and no
    /// retained root/config, so a disconnect never respawns here.
    fn test_thread() -> (RefreshThread, std::sync::mpsc::Sender<Outcome>) {
        let (request_tx, _request_rx) = std::sync::mpsc::channel::<Msg>();
        let (recycle_tx, _recycle_rx) =
            std::sync::mpsc::sync_channel::<registry::Listing>(1);
        let (result_tx, result_rx) = std::sync::mpsc::channel::<Outcome>();
        let thread = RefreshThread {
            inner: std::sync::Mutex::new(RefreshInner {
                request_tx: Some(request_tx),
                recycle_tx: Some(recycle_tx),
                result_rx,
                handle: None,
                root: None,
                cfg: None,
                last_respawn: None,
                refreshing_since: None,
            }),
        };
        (thread, result_tx)
    }

    #[test]
    fn drain_applies_every_queued_outcome_before_reporting_disconnect() {
        // DB-01: outcomes queued before the sender drops must ALL be applied
        // by the one drain loop, in order, before `Disconnected` is acted
        // on — none may be consumed by a later probe and thrown away.
        let (thread, result_tx) = test_thread();
        let mut app = test_app(vec![worker_named("w1")]);
        let mut tick = LoopState::new(0);
        tick.refreshing = true;
        result_tx
            .send(pass_outcome(
                vec![worker_named("w1")],
                vec![("w1".to_string(), head("first"))],
            ))
            .unwrap();
        result_tx
            .send(pass_outcome(
                vec![worker_named("w1")],
                vec![("w1".to_string(), head("second"))],
            ))
            .unwrap();
        drop(result_tx);

        thread.drain(&mut app, &mut tick);

        assert!(!tick.refreshing, "a drained pass clears the flight gate");
        assert_eq!(
            app.results.get("w1").map(|h| &*h.summary),
            Some("second"),
            "both queued outcomes applied in order, the last one wins"
        );
    }

    #[test]
    fn drain_outcomes_reports_empty_without_consuming() {
        // DB-01: an empty channel is reported, not probed twice. A later
        // outcome still arrives intact on the next drain.
        let (result_tx, result_rx) = std::sync::mpsc::channel::<Outcome>();
        let mut seen = Vec::new();
        let end = drain_outcomes(&result_rx, &mut |o| seen.push(o));
        assert_eq!(end, DrainEnd::Empty);
        assert!(seen.is_empty());

        result_tx.send(pass_outcome(Vec::new(), Vec::new())).unwrap();
        let end = drain_outcomes(&result_rx, &mut |o| seen.push(o));
        assert_eq!(end, DrainEnd::Empty);
        assert_eq!(seen.len(), 1, "the outcome sent after the empty drain is kept");
    }

    #[test]
    fn result_heads_survive_idle_passes_for_live_workers_only() {
        // DB-03: a pass in which a worker's outbox did not grow carries no
        // fresh head for it; the retained head must survive the wholesale
        // replacement, while a head whose worker left the list is dropped.
        let (thread, result_tx) = test_thread();
        let mut app = test_app(vec![worker_named("w1")]);
        app.results.insert("w1".to_string(), head("done thing"));
        app.results.insert("gone".to_string(), head("stale"));
        let mut tick = LoopState::new(0);
        tick.refreshing = true;
        result_tx
            .send(pass_outcome(vec![worker_named("w1")], Vec::new()))
            .unwrap();

        thread.drain(&mut app, &mut tick);

        assert_eq!(
            app.results.get("w1").map(|h| &*h.summary),
            Some("done thing"),
            "idle pass must not blank the retained head"
        );
        assert!(!app.results.contains_key("gone"), "departed worker's head dropped");
    }

    #[test]
    fn merge_results_keeps_live_and_lets_fresh_heads_win() {
        let retained = std::collections::HashMap::from([
            ("a".to_string(), head("old a")),
            ("c".to_string(), head("old c")),
        ]);
        let live: std::collections::HashSet<&str> = ["a", "b"].into_iter().collect();
        let merged = merge_results(
            retained,
            &live,
            vec![("b".to_string(), head("new b")), ("a".to_string(), head("new a"))],
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged.get("a").unwrap().summary.as_ref(), "new a");
        assert_eq!(merged.get("b").unwrap().summary.as_ref(), "new b");
    }

    #[test]
    fn watchdog_trips_at_the_bound_not_before() {
        let now = Instant::now();
        let at_bound = now.checked_sub(REFRESH_WATCHDOG).unwrap();
        let inside = now
            .checked_sub(REFRESH_WATCHDOG.checked_sub(Duration::from_secs(1)).unwrap())
            .unwrap();
        assert!(watchdog_due(true, Some(at_bound), now), "equality trips (>=)");
        assert!(!watchdog_due(true, Some(inside), now));
        assert!(!watchdog_due(false, Some(at_bound), now), "no flight, no watchdog");
        assert!(!watchdog_due(true, None, now));
    }

    #[test]
    fn respawn_is_due_first_time_and_after_cooldown_not_between() {
        let now = Instant::now();
        assert!(respawn_due(None, now));
        assert!(!respawn_due(Some(now), now), "just respawned: cooldown");
        let at_cooldown = now.checked_sub(RESPAWN_COOLDOWN).unwrap();
        assert!(respawn_due(Some(at_cooldown), now), "equality is due (>=)");
    }

    #[cfg(unix)]
    #[test]
    fn read_result_head_refuses_a_symlinked_outbox() {
        // DB-09: `O_NOFOLLOW` refuses a final-component symlink even when it
        // points at a perfectly good result file.
        let dir = temp_dir("symlink");
        let target = dir.join("target.jsonl");
        std::fs::write(&target, format!("{}\n", result(true, "linked", &[]))).unwrap();
        let link = dir.join("OUTBOX.jsonl");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_result_head(&link).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn read_result_head_refuses_a_fifo_without_blocking() {
        // DB-09: `O_NONBLOCK` lets the open return on a FIFO so the `fstat`
        // refusal happens instead of parking the refresh thread forever.
        // (If the open blocked, this test would hang rather than fail.)
        let dir = temp_dir("fifo");
        let fifo = dir.join("OUTBOX.jsonl");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success(), "mkfifo failed");
        assert!(read_result_head(&fifo).is_none());
    }

    fn pass_outcome_feed(
        workers: Vec<crate::registry::Worker>,
        feed: Vec<crate::feed::Feed>,
        results: Vec<(String, ResultHead)>,
    ) -> Outcome {
        Outcome::Pass(Ok(tui::Refresh {
            pass: 1,
            workers,
            warning: None,
            feed,
            results,
        }))
    }

    fn feed_entry(name: &str, lines: u64) -> crate::feed::Feed {
        crate::feed::Feed {
            name: name.into(),
            lines,
            grew: false,
        }
    }

    /// An app one pass away from idle backoff, displaying a known badge
    /// and result head for `w1`.
    fn backed_off_app() -> (App, LoopState) {
        let mut app = test_app(vec![worker_named("w1")]);
        app.feed.insert("w1".to_string(), 3);
        app.results.insert("w1".to_string(), head("same"));
        let mut tick = LoopState::new(0);
        tick.idle_passes = 2;
        tick.dirty = false;
        tick.refreshing = true;
        (app, tick)
    }

    fn drain_one(app: &mut App, tick: &mut LoopState, outcome: Outcome) {
        let (thread, result_tx) = test_thread();
        result_tx.send(outcome).unwrap();
        thread.drain(app, tick);
    }

    fn same_pass(results: Vec<(String, ResultHead)>) -> Outcome {
        pass_outcome_feed(
            vec![worker_named("w1")],
            vec![feed_entry("w1", 3)],
            results,
        )
    }

    #[test]
    fn unchanged_pass_backs_off_and_does_not_paint() {
        // DB-07 control: a pass identical in records, feed and result
        // heads is idle — the cadence backs off and no repaint is
        // forced around an unchanged screen.
        let (mut app, mut tick) = backed_off_app();
        drain_one(&mut app, &mut tick, same_pass(vec![("w1".to_string(), head("same"))]));
        assert_eq!(tick.idle_passes, 3, "identical pass backs off one more step");
        assert!(!tick.dirty, "identical pass must not force a recompose");
    }

    #[test]
    fn results_change_alone_resets_backoff_and_paints() {
        // DB-07: only the retained result head changes. The old
        // name/status/updated predicate called this idle and backed off
        // to 10 s / 30 s around a visibly changed result line.
        let (mut app, mut tick) = backed_off_app();
        drain_one(&mut app, &mut tick, same_pass(vec![("w1".to_string(), head("new"))]));
        assert_eq!(tick.idle_passes, 0, "a result-head change is a change");
        assert!(tick.dirty, "a result-head change repaints");
        assert_eq!(app.results.get("w1").map(|h| &*h.summary), Some("new"));
    }

    #[test]
    fn feed_change_alone_resets_backoff_and_paints() {
        // DB-07: only the unread count moves (badge `feed - seen`).
        let (mut app, mut tick) = backed_off_app();
        drain_one(
            &mut app,
            &mut tick,
            pass_outcome_feed(
                vec![worker_named("w1")],
                vec![feed_entry("w1", 4)],
                vec![("w1".to_string(), head("same"))],
            ),
        );
        assert_eq!(tick.idle_passes, 0);
        assert!(tick.dirty);
    }

    #[test]
    fn health_change_alone_resets_backoff_and_paints() {
        // DB-07: only `health` moves — the row's ` · stalled` suffix. The
        // raw pane-activity stamp that produced it is neither drawn nor
        // compared (it is no longer stored): it moves on every byte the
        // harness writes, which pinned the cadence at 2 s forever.
        let (mut app, mut tick) = backed_off_app();
        let mut stalled = worker_named("w1");
        stalled.health = crate::worker::Health::Stalled;
        drain_one(
            &mut app,
            &mut tick,
            pass_outcome_feed(
                vec![stalled],
                vec![feed_entry("w1", 3)],
                vec![("w1".to_string(), head("same"))],
            ),
        );
        assert_eq!(tick.idle_passes, 0, "a health change is a change");
        assert!(tick.dirty, "a health change repaints");
    }

    #[test]
    fn idle_flag_change_alone_resets_backoff_and_paints() {
        // DB-07: only `idle` moves — the row's ` · idle` marker.
        let (mut app, mut tick) = backed_off_app();
        let mut idle = worker_named("w1");
        idle.idle = true;
        drain_one(
            &mut app,
            &mut tick,
            pass_outcome_feed(
                vec![idle],
                vec![feed_entry("w1", 3)],
                vec![("w1".to_string(), head("same"))],
            ),
        );
        assert_eq!(tick.idle_passes, 0, "an idle-flag change is a change");
        assert!(tick.dirty, "an idle-flag change repaints");
    }

    #[test]
    fn task_change_alone_resets_backoff_and_paints() {
        // DB-07: only the task text changes — same name/status/updated.
        let (mut app, mut tick) = backed_off_app();
        let mut changed = worker_named("w1");
        changed.task = "a different task".into();
        drain_one(
            &mut app,
            &mut tick,
            pass_outcome_feed(
                vec![changed],
                vec![feed_entry("w1", 3)],
                vec![("w1".to_string(), head("same"))],
            ),
        );
        assert_eq!(tick.idle_passes, 0);
        assert!(tick.dirty);
    }

    #[test]
    fn refresh_follows_the_selected_worker_by_name() {
        // DB-07 selection by identity: a pass that inserts a row ahead of
        // the selected worker keeps the cursor on the same worker.
        let mut app = test_app(vec![worker_named("a"), worker_named("b")]);
        app.selected = 1;
        let mut tick = LoopState::new(0);
        tick.refreshing = true;
        drain_one(
            &mut app,
            &mut tick,
            pass_outcome(vec![
                worker_named("x"),
                worker_named("a"),
                worker_named("b"),
            ], Vec::new()),
        );
        assert_eq!(app.workers[app.selected].name.as_ref(), "b");
    }

}

