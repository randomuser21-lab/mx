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
use std::time::Instant;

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
    // writer appends to is read.
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let len = meta.len();
    let start = len.saturating_sub(RESULT_TAIL_CAP);
    let mut file = fs::File::open(path).ok()?;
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

/// The refresh helper: one thread that owns the registry scan and the tmux
/// sweep, so the draw loop never blocks on either of them.
pub(super) struct RefreshThread {
    request_tx: Option<std::sync::mpsc::Sender<Msg>>,
    recycle_tx: Option<std::sync::mpsc::SyncSender<registry::Listing>>,
    result_rx: std::sync::mpsc::Receiver<Outcome>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RefreshThread {
    pub(super) fn start(root: PathBuf, cfg: Config) -> Self {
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
        let handle = {
            std::thread::spawn(move || {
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
                            let (warning, activity) =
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
                                activity,
                                results,
                            }
                        });
                    if result_tx.send(Outcome::Pass(outcome)).is_err() {
                        break;
                    }
                    // Coalesce whatever piled up while this pass ran: a pass
                    // already superseded by a newer request is dropped here.
                    while request_rx.try_recv().is_ok() {}
                }
            })
        };
        Self {
            request_tx: Some(request_tx),
            recycle_tx: Some(recycle_tx),
            result_rx,
            handle: Some(handle),
        }
    }

    /// Ask for a pass if the period elapsed and none is already in flight.
    pub(super) fn maybe_request(&self, tick: &mut LoopState) {
        if tick.refreshing || tick.last_refresh.elapsed() < tick.refresh_period() {
            return;
        }
        let sent = self
            .request_tx
            .as_ref()
            .is_some_and(|tx| tx.send(Msg::Pass).is_ok());
        if sent {
            tick.refreshing = true;
            // A fresh pass is in flight: the next dead-thread report, if any,
            // is a new incident worth logging.
            tick.refresh_failed_logged = false;
        }
        tick.last_refresh = Instant::now();
    }

    /// Apply every answer waiting on the channel.
    pub(super) fn drain(&self, app: &mut App, tick: &mut LoopState) {
        let held_pass = &mut tick.held_pass;
        let recycle = self.recycle_tx.as_ref();
        let dirty = &mut tick.dirty;
        while let Ok(outcome) = self.result_rx.try_recv() {
            match outcome {
                Outcome::Pass(outcome) => {
                    // A pass means no pass is in flight any more.
                    tick.refreshing = false;
                    match outcome {
                        Ok(refresh) => {
                            if let Some(warning) = refresh.warning {
                                log::warning("dashboard", &warning);
                                app.toast = Some((warning, now_secs()));
                            }
                            // Hand the outgoing list to the refresher: it reuses
                            // every record whose file it has not touched, so a
                            // steady-state refresh allocates no worker strings.
                            let old = std::mem::replace(&mut app.workers, refresh.workers);
                            // Judged before the handoff below moves `old` into
                            // the recycle channel: a pass that changed nothing
                            // is one more reason to believe the screen is idle.
                            let unchanged = app.workers.len() == old.len()
                                && app.workers.iter().zip(old.iter()).all(|(a, b)| {
                                    a.name == b.name
                                        && a.status == b.status
                                        && a.updated == b.updated
                                });
                            if !old.is_empty() {
                                if let Some(recycle) = recycle {
                                    let _ = recycle.try_send(registry::Listing {
                                        pass: *held_pass,
                                        // The dashboard's own list carries no
                                        // steadiness claim: the refresher must
                                        // re-check it rather than trust a
                                        // recycled flag.
                                        steady: false,
                                        workers: old,
                                    });
                                }
                            }
                            *held_pass = refresh.pass;
                            app.pane_activity = refresh.activity;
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
                            app.results = refresh.results.into_iter().collect();
                            // The first change snaps the cadence back to the
                            // 2 s figure.
                            tick.idle_passes = if unchanged {
                                tick.idle_passes.saturating_add(1)
                            } else {
                                0
                            };
                        }
                        Err(e) => {
                            log::error("dashboard refresh", &e);
                            app.toast = Some((e, now_secs()));
                        }
                    }
                }
            }
            *dirty = true;
        }
        // The channel is empty now. If it is also disconnected, the refresh
        // thread is gone — it panicked mid-pass. Left alone, `refreshing` stays
        // true forever, no new pass is ever requested, and the dashboard
        // silently freezes on its last list. Log it and clear the flag so the
        // next tick asks for a fresh pass.
        if matches!(
            self.result_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ) {
            if !tick.refresh_failed_logged {
                log::error("dashboard refresh", "refresh thread stopped unexpectedly");
                tick.refresh_failed_logged = true;
            }
            tick.refreshing = false;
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
        self.request_tx.take();
        self.recycle_tx.take();
        if let Some(handle) = self.handle.take() {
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
}
