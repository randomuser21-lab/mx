//! Worker lifecycle event log and finish hook.
//!
//! Every worker status transition is appended as one compact JSON line to
//! `<state dir>/events.jsonl`. The log is the source `mx worker watch` tails,
//! which is what lets `--since` replay transitions that happened while the
//! caller was busy elsewhere. The same transition path runs the configured
//! `[notifications] on_worker_finish` command once per finished incarnation.
//!
//! Transitions are deduplicated against the last status the log carries for the
//! same incarnation. Refresh synthesizes `exited` in memory without persisting
//! it, so the same synthetic transition is observed on every refresh tick; that
//! check is what keeps it one event (and one hook run) instead of one per tick.
//!
//! Three files, all in the state directory:
//!
//! - `events.jsonl`, the log, and `events.jsonl.1`, the one before it. The log
//!   rotates at [`ROTATE_BYTES`]; sequence numbers go on across a rotation.
//! - `events.state`, a [`Digest`] of the log: the last number and the last
//!   status per worker. It is what lets a reader start near the end of the log,
//!   and what remembers a worker whose events were rotated away. It is allowed
//!   to lag, because every load applies the log written after it, so a crash
//!   between the two writes repairs itself.
//!
//! The record is the truth and the log follows it: an event that could not be
//! written (a lock timeout, a full disk, a crash after the record was saved)
//! leaves the two different, and [`observe`] records it on the next refresh.

use super::result::{
    bounded_report, field, incarnation_id, incarnation_id_into, last_result, written_since, Stamp,
};
use super::{Json, Worker};
use crate::config::Config;
use crate::util::{
    atomic_write_durable, display_safe, ensure_dir, now_secs, open_regular, outbox_path_into,
    project_state_dir, O_NOFOLLOW,
};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

/// Size past which the next event starts a new log file.
const ROTATE_BYTES: u64 = 4 << 20;

/// Most bytes one read of the log takes. Only a log from before rotation is
/// longer; its most recent bytes are what `--since` and dedup need.
const MAX_LOG_BYTES: u64 = 16 << 20;

/// How far `events.state` may lag behind the log before it is written again.
/// Every fresh process reads that much of the log.
const STATE_LAG_BYTES: u64 = 64 << 10;

/// First line of `events.state`, up to its numbers.
const STATE_HEADER: &str = "mx-events 2";

/// One lifecycle event as written to `events.jsonl`.
#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub seq: u64,
    pub ts: u64,
    pub kind: String,
    pub name: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub report: String,
    pub incarnation: String,
    /// The worker was put back to work, whatever the log said of it before.
    reopened: bool,
    /// Set when this takes back a reopening: when the turn that counts again
    /// began.
    since: Option<u64>,
    pub raw: String,
}

fn events_path(root: &Path) -> PathBuf {
    project_state_dir(root).join("events.jsonl")
}

fn rotated_path(path: &Path) -> PathBuf {
    path.with_extension("jsonl.1")
}

fn state_path(root: &Path) -> PathBuf {
    project_state_dir(root).join("events.state")
}

fn lock_path(root: &Path) -> PathBuf {
    project_state_dir(root).join("events.lock")
}

fn parse_line(line: &str) -> Option<Event> {
    let value = Json::parse(line).ok()?;
    let items = value.as_object()?;
    let u64_field = |key: &str| field(items, key).and_then(Json::as_u64);
    let string_field = |key: &str| {
        field(items, key)
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let seq = u64_field("seq")?;
    let ts = u64_field("ts").unwrap_or(0);
    let exit_code = match field(items, "exit_code") {
        Some(Json::Number(n)) => n.parse::<i64>().ok(),
        _ => None,
    };
    Some(Event {
        seq,
        ts,
        kind: string_field("event"),
        name: string_field("name"),
        status: string_field("status"),
        exit_code,
        report: string_field("report"),
        incarnation: string_field("incarnation"),
        reopened: matches!(field(items, "reopened"), Some(Json::Bool(true))),
        since: u64_field("since"),
        raw: line.trim_end_matches(['\r', '\n']).to_string(),
    })
}

/// How much of the log a reader has seen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Position {
    /// Last sequence number read.
    pub seq: u64,
    /// Inode of the file `offset` is in, 0 before the first read.
    file: u64,
    /// Start of the first line not read yet.
    offset: u64,
}

/// The complete lines of one log file from some offset on.
struct Tail {
    file: u64,
    end: u64,
    events: Vec<Event>,
}

/// Read `path` from `from`, which must be the start of a line; `None` when it
/// is not one, so this is not the file that offset was taken in. An unterminated
/// last line waits: its writer is still at it.
fn read_tail(path: &Path, from: u64) -> Option<Tail> {
    let (mut file, meta) = open_regular(path).ok()?;
    let len = meta.len();
    if from > len {
        return None;
    }
    let start = from.max(len.saturating_sub(MAX_LOG_BYTES));
    let mut bytes = Vec::new();
    // One byte more, to see the end of the line before.
    let before = start.saturating_sub(1);
    file.seek(SeekFrom::Start(before)).ok()?;
    file.take(len - before).read_to_end(&mut bytes).ok()?;
    let mut text = &bytes[usize::from(start > 0).min(bytes.len())..];
    let mut end = start;
    if start > 0 && bytes.first() != Some(&b'\n') {
        if start == from {
            return None;
        }
        let skipped = text.iter().position(|b| *b == b'\n')? + 1;
        text = &text[skipped..];
        end += skipped as u64;
    }
    let complete = text.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    Some(Tail {
        file: meta.ino(),
        end: end + complete as u64,
        events: String::from_utf8_lossy(&text[..complete])
            .lines()
            .filter_map(parse_line)
            .collect(),
    })
}

impl Position {
    /// Start after event `seq`, wherever it is.
    pub(crate) fn after(seq: u64) -> Position {
        Position {
            seq,
            ..Position::default()
        }
    }

    /// The events after this position, in order, moving it past them. Costs one
    /// `stat` when the log did not grow.
    fn advance(&mut self, path: &Path) -> Vec<Event> {
        let inode = |path: &Path| fs::symlink_metadata(path).map(|m| (m.ino(), m.len()));
        if let Ok((file, len)) = inode(path) {
            if file == self.file {
                if len == self.offset {
                    return Vec::new();
                }
                if let Some(tail) = read_tail(path, self.offset) {
                    // A jump in the numbers: the inode was used again for a
                    // later log.
                    if tail.events.first().is_none_or(|e| e.seq <= self.seq + 1) {
                        return self.take(tail);
                    }
                }
            }
        }
        // The first read, or the log was rotated since the last one.
        let current = read_tail(path, 0);
        let mut events = Vec::new();
        let continues = |tail: &Tail| tail.events.first().is_some_and(|e| e.seq <= self.seq + 1);
        if !current.as_ref().is_some_and(continues) {
            let rotated = rotated_path(path);
            let from = match inode(&rotated) {
                Ok((file, _)) if file == self.file => self.offset,
                _ => 0,
            };
            if let Some(tail) = read_tail(&rotated, from) {
                events = self.take(tail);
            }
        }
        if let Some(tail) = current {
            events.extend(self.take(tail));
        }
        events
    }

    fn take(&mut self, tail: Tail) -> Vec<Event> {
        self.file = tail.file;
        self.offset = tail.end;
        let mut events = tail.events;
        events.retain(|event| {
            let new = event.seq > self.seq;
            self.seq = self.seq.max(event.seq);
            new
        });
        events
    }
}

/// What the log last said about one worker name.
#[derive(Clone, Debug)]
struct Last {
    incarnation: String,
    status: String,
    /// When this turn of the incarnation began: its first event, or the one
    /// that took it out of a finished status. An older result is not its own.
    since: u64,
    /// The hook ran for an `exited` that mx inferred. Two observers that do not
    /// see the same tmux server report `exited` and `running` in turn, so it
    /// does not run for the next one until something reopens the worker.
    exit_told: bool,
}

/// The log, reduced to what recording the next event needs.
#[derive(Default)]
struct Digest {
    /// Everything up to here is counted in.
    at: Position,
    /// When the log began. A record older than it may never have had an event.
    began: u64,
    workers: HashMap<String, Last>,
    /// Where `events.state` stands, as far as this process knows.
    saved: Position,
}

impl Digest {
    fn read(root: &Path) -> Digest {
        open_regular(&state_path(root))
            .ok()
            .and_then(|(mut file, _)| {
                let mut text = String::new();
                file.read_to_string(&mut text).ok()?;
                Digest::parse(&text)
            })
            .unwrap_or_default()
    }

    /// `None` for anything but a complete file: the log is read again then.
    fn parse(text: &str) -> Option<Digest> {
        let (head, rest) = text.split_once('\n')?;
        let numbers: Vec<u64> = head
            .strip_prefix(STATE_HEADER)?
            .split_whitespace()
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        let &[seq, file, offset, began] = numbers.as_slice() else {
            return None;
        };
        let mut workers = HashMap::new();
        let mut lines = rest.lines();
        loop {
            let line = lines.next()?;
            if line == "end" {
                break;
            }
            let mut fields = line.splitn(5, '\t');
            let (status, since, exit_told, incarnation, name) = (
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
            );
            workers.insert(
                name.to_string(),
                Last {
                    incarnation: incarnation.to_string(),
                    status: status.to_string(),
                    since: since.parse().ok()?,
                    exit_told: exit_told == "1",
                },
            );
        }
        let at = Position { seq, file, offset };
        Some(Digest {
            at,
            began,
            workers,
            saved: at,
        })
    }

    fn save(&mut self, root: &Path, durable: bool) -> std::io::Result<()> {
        let Position { seq, file, offset } = self.at;
        let mut text = format!("{STATE_HEADER} {seq} {file} {offset} {}\n", self.began);
        for (name, last) in &self.workers {
            // Neither can be in a name mx accepted; it would break the line.
            if [name, &last.incarnation, &last.status]
                .iter()
                .any(|field| field.contains(['\t', '\n']))
            {
                continue;
            }
            let _ = writeln!(
                text,
                "{}\t{}\t{}\t{}\t{name}",
                last.status,
                last.since,
                u8::from(last.exit_told),
                last.incarnation
            );
        }
        text.push_str("end\n");
        atomic_write_durable(&state_path(root), &text, durable)?;
        self.saved = self.at;
        Ok(())
    }

    /// Count in what was appended to the log since.
    fn catch_up(&mut self, root: &Path) {
        for event in self.at.advance(&events_path(root)) {
            if self.began == 0 {
                self.began = event.ts;
            }
            match self.workers.get_mut(&event.name) {
                Some(last) if last.incarnation == event.incarnation => {
                    if finished(&last.status) && !finished(&event.status) {
                        last.since = event.ts;
                        // What was reported ends only when somebody reopens
                        // the worker. `exited` may just have been wrong.
                        last.exit_told &= last.status == "exited";
                    }
                    if let Some(since) = event.since {
                        last.since = since;
                    }
                    last.exit_told &= !event.reopened;
                    last.exit_told |= event.status == "exited";
                    last.status = event.status;
                }
                _ => {
                    self.workers.insert(
                        event.name,
                        Last {
                            incarnation: event.incarnation,
                            exit_told: event.status == "exited",
                            status: event.status,
                            since: event.ts,
                        },
                    );
                }
            }
        }
    }

    /// Write `events.state` when it lags too far. Safe without the lock: an
    /// older copy landing late only means more of the log to read.
    fn save_if_behind(&mut self, root: &Path) {
        let behind = if self.at.file == self.saved.file {
            self.at.offset.abs_diff(self.saved.offset) > STATE_LAG_BYTES
        } else {
            self.saved != Position::default() || self.at.offset > STATE_LAG_BYTES
        };
        if behind {
            // A reader may not write here; the lag costs it time, no more.
            let _ = self.save(root, false);
        }
    }

    fn last(&self, worker: &Worker, incarnation: &str) -> Option<&Last> {
        self.workers
            .get(&*worker.name)
            .filter(|last| last.incarnation == incarnation)
    }

    /// Drop the names without a record. Called once per rotation, so that the
    /// names of forgotten workers do not add up for ever.
    fn forget_removed(&mut self, root: &Path) {
        let Ok(live) = super::store::record_paths(root) else {
            return;
        };
        let live: std::collections::HashSet<String> =
            live.into_iter().map(|(name, _)| name).collect();
        let dir = super::workers_dir(root);
        self.workers.retain(|name, _| {
            live.contains(name) || super::may_have_record(&dir, &super::file_stem(name))
        });
    }
}

fn finished(status: &str) -> bool {
    super::is_finished_status(status)
}

/// Run `f` on the up-to-date digest of this project's log.
///
/// The digest stays in memory between calls, so a refresh loop pays one `stat`
/// per pass. `f` runs under that memory's lock and must not come back here.
fn with_digest<T>(root: &Path, f: impl FnOnce(&mut Digest) -> T) -> T {
    static CACHE: Mutex<Option<(PathBuf, Digest)>> = Mutex::new(None);
    let state = state_path(root);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.as_ref().is_none_or(|(path, _)| *path != state) {
        *cache = Some((state, Digest::read(root)));
    }
    let (_, digest) = cache.as_mut().expect("filled above");
    digest.catch_up(root);
    digest.save_if_behind(root);
    f(digest)
}

/// The current end of the log.
pub(crate) fn end_of_log(root: &Path) -> Position {
    with_digest(root, |digest| digest.at)
}

/// The events after `position`, in order, moving it past them.
pub(crate) fn read_since(root: &Path, position: &mut Position) -> Vec<Event> {
    position.advance(&events_path(root))
}

/// When the current turn of `worker` began, as far as the log knows.
pub(crate) fn turn_began(root: &Path, worker: &Worker) -> u64 {
    let incarnation = incarnation_id(worker);
    with_digest(root, |digest| {
        digest
            .last(worker, &incarnation)
            .map_or(worker.created, |last| last.since)
    })
}

/// The summary of the result this turn of `worker` reported, if any.
fn latest_report(root: &Path, worker: &Worker, since: u64) -> String {
    let stamp = Stamp::of(root, worker);
    let line = last_result(&outbox_path_into(&worker.name, &worker.dir), |line| {
        stamp.wrote(line) != Some(false) && written_since(line, since)
    });
    let summary = line
        .as_deref()
        .and_then(|line| field(line, "summary"))
        .and_then(Json::as_str)
        .unwrap_or_default();
    bounded_report(summary).into_owned()
}

struct EventLock {
    _file: fs::File,
}

fn acquire_lock(root: &Path) -> Result<EventLock, String> {
    let state = project_state_dir(root);
    ensure_dir(&state).map_err(|e| format!("cannot create {}: {e}", state.display()))?;
    let path = lock_path(root);
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    crate::util::lock_file(&file).map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    Ok(EventLock { _file: file })
}

/// Append complete lines, all of them or none. The caller holds the event lock.
fn append(path: &Path, lines: &str) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("cannot append to {}: {e}", path.display());
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let len = file.metadata().map_err(failed)?.len();
    if let Err(e) = file.write_all(lines.as_bytes()) {
        let _ = file.set_len(len);
        return Err(failed(e));
    }
    let _ = file.sync_data();
    Ok(())
}

fn exit_code(status: &str) -> Option<i64> {
    match status {
        "done" => Some(0),
        "error" => Some(1),
        _ => None,
    }
}

fn render_event(
    seq: u64,
    ts: u64,
    kind: &str,
    worker: &Worker,
    prev_status: &str,
    report: &str,
    origin: Origin,
) -> String {
    let mut out = String::with_capacity(256);
    let _ = write!(out, "{{\"seq\":{seq},\"event\":");
    super::json_string_into(&mut out, kind);
    out.push_str(",\"name\":");
    super::json_string_into(&mut out, &worker.name);
    out.push_str(",\"status\":");
    super::json_string_into(&mut out, &worker.status);
    out.push_str(",\"prev_status\":");
    super::json_string_into(&mut out, prev_status);
    out.push_str(",\"exit_code\":");
    match exit_code(&worker.status) {
        Some(code) => {
            let _ = write!(out, "{code}");
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"report\":");
    super::json_string_into(&mut out, report);
    out.push_str(",\"dir\":");
    super::json_string_into(&mut out, &worker.dir.to_string_lossy());
    out.push_str(",\"harness\":");
    super::json_string_into(&mut out, &worker.harness);
    out.push_str(",\"incarnation\":");
    super::json_string_into(&mut out, &incarnation_id(worker));
    match origin {
        Origin::Status => {}
        Origin::Reopened => out.push_str(",\"reopened\":true"),
        Origin::Undone(since) => {
            let _ = write!(out, ",\"since\":{since}");
        }
    }
    let _ = write!(out, ",\"ts\":{ts}}}");
    out
}

/// Where an event comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A status that was written, or seen by a refresh.
    Status,
    /// A message or a relaunch: the worker works again.
    Reopened,
    /// The reopening failed, and this is the status from before it. The value
    /// is what [`turn_began`] said then.
    Undone(u64),
}

/// Record a status transition for `worker`. `prev_status` is the status the
/// caller observed before the write (empty for a newly created record);
/// `None` for `cfg` loads the config to find the finish hook.
///
/// Deduplicated against the last event for the same incarnation. Failures are
/// logged and never fail the state write that triggered them; [`observe`]
/// records the event later.
pub(crate) fn record_transition(
    root: &Path,
    worker: &Worker,
    prev_status: &str,
    cfg: Option<&Config>,
) {
    record(root, &[(worker, prev_status)], cfg, Origin::Status);
}

/// [`record_transition`] for several new workers, in one append.
pub(crate) fn record_spawned(root: &Path, workers: &[&Worker]) {
    let batch: Vec<(&Worker, &str)> = workers.iter().map(|worker| (*worker, "")).collect();
    record(root, &batch, None, Origin::Status);
}

/// Record that a message or a relaunch of the same incarnation put `worker`
/// back to work, so that its next end is news again.
pub(crate) fn record_reopened(root: &Path, worker: &Worker, prev_status: &str) {
    record(root, &[(worker, prev_status)], None, Origin::Reopened);
}

/// Record that `worker` is back to the status it was reopened from, with the
/// turn that began at `since`. It ended before: the hook does not run.
pub(crate) fn record_undone(root: &Path, worker: &Worker, since: u64) {
    record(root, &[(worker, "running")], None, Origin::Undone(since));
}

/// Record what a refresh pass sees and the log does not say yet: an `exited` it
/// synthesized, or a transition whose event could not be written at the time.
///
/// `seen` holds the workers whose state the pass could judge, as an index into
/// `workers` and the status before the pass.
pub(crate) fn observe(
    root: &Path,
    workers: &[Worker],
    seen: &[(usize, Arc<str>)],
    cfg: Option<&Config>,
) {
    let mut incarnation = String::new();
    let due: Vec<&(usize, Arc<str>)> = with_digest(root, |digest| {
        seen.iter()
            .filter(|(at, before)| {
                let worker = &workers[*at];
                incarnation_id_into(worker, &mut incarnation);
                match digest.last(worker, &incarnation) {
                    Some(last) => last.status != *worker.status,
                    // Not a word about it: a record from before the log, unless
                    // it is younger than the log.
                    None => {
                        worker.status != *before
                            || (digest.began > 0 && worker.created >= digest.began)
                    }
                }
            })
            .collect()
    });
    if due.is_empty() {
        return;
    }
    // The list may be older than the log by now. Only what the record still
    // says under its lock is an event; without the lock the next pass retries.
    let Ok(_lock) = super::lock(root) else {
        return;
    };
    let due: Vec<(&Worker, &str)> = due
        .into_iter()
        .map(|(at, before)| (&workers[*at], &**before))
        .filter(|(worker, _)| still_true(root, worker))
        .collect();
    record(root, &due, cfg, Origin::Status);
}

fn still_true(root: &Path, seen: &Worker) -> bool {
    let Ok(Some(live)) = super::find(root, &seen.name) else {
        return false;
    };
    // Refresh infers `exited` without saving it. The record must be the one it
    // was inferred from.
    let inferred =
        &*seen.status == "exited" && live.updated == seen.updated && !finished(&live.status);
    live.same_incarnation(seen) && (live.status == seen.status || inferred)
}

/// A finished worker to run the hook for.
struct Finish<'a> {
    worker: &'a Worker,
    kind: &'static str,
    exit_code: Option<i64>,
    report: String,
}

fn record(root: &Path, batch: &[(&Worker, &str)], cfg: Option<&Config>, origin: Origin) {
    if batch.is_empty() {
        return;
    }
    match append_events(root, batch, origin) {
        Ok(finishes) => {
            for finish in finishes {
                run_hook(
                    root,
                    cfg,
                    finish.worker,
                    finish.kind,
                    finish.exit_code,
                    &finish.report,
                );
            }
        }
        Err(e) => {
            let names: Vec<&str> = batch.iter().map(|(worker, _)| &*worker.name).collect();
            crate::log::warning(
                "events",
                &format!(
                    "could not record lifecycle event for `{}`: {}; the next refresh tries again",
                    display_safe(&names.join("`, `"), false),
                    display_safe(&e, false)
                ),
            );
        }
    }
}

fn append_events<'a>(
    root: &Path,
    batch: &[(&'a Worker, &str)],
    origin: Origin,
) -> Result<Vec<Finish<'a>>, String> {
    let _lock = acquire_lock(root)?;
    let path = events_path(root);
    with_digest(root, |digest| {
        // A crash can leave half a line, or a whole one without its newline.
        if fs::symlink_metadata(&path)
            .is_ok_and(|m| m.ino() == digest.at.file && m.len() > digest.at.offset)
        {
            append(&path, "\n")?;
            digest.catch_up(root);
        }
        let mut lines = String::new();
        let mut finishes = Vec::new();
        let mut seq = digest.at.seq;
        for (worker, prev_status) in batch {
            let last = digest.last(worker, &incarnation_id(worker));
            let exit_told = last.is_some_and(|last| last.exit_told);
            let origin = match origin {
                Origin::Reopened if !exit_told => Origin::Status,
                origin => origin,
            };
            if origin != Origin::Reopened && last.is_some_and(|last| last.status == *worker.status)
            {
                continue;
            }
            let prev = last.map_or(*prev_status, |last| last.status.as_str());
            let ended = finished(&worker.status) && !matches!(origin, Origin::Undone(_));
            let kind = if ended {
                "worker.finished"
            } else if last.is_none() && prev_status.is_empty() {
                "worker.spawned"
            } else {
                "worker.status"
            };
            let report = if ended {
                let since = last.map_or(worker.created, |last| last.since);
                latest_report(root, worker, since)
            } else {
                String::new()
            };
            seq = seq.saturating_add(1);
            lines.push_str(&render_event(
                seq,
                now_secs(),
                kind,
                worker,
                prev,
                &report,
                origin,
            ));
            lines.push('\n');
            // A finished worker finishes once, whatever closes it afterwards.
            // Only a guess of mx (`exited`, an inferred `error`) can be followed
            // by a report, and that report is the real end.
            let guessed = exit_told || matches!(prev, "exited" | "error");
            let reported = matches!(&*worker.status, "done" | "error");
            let known = exit_told || finished(prev);
            if ended && (!known || (guessed && reported)) {
                finishes.push(Finish {
                    worker,
                    kind,
                    exit_code: exit_code(&worker.status),
                    report,
                });
            }
        }
        if lines.is_empty() {
            return Ok(finishes);
        }
        if digest.at.offset >= ROTATE_BYTES {
            // The digest first: from here on it alone knows the workers whose
            // last event goes out of reach.
            digest.forget_removed(root);
            let rotated = digest
                .save(root, true)
                .and_then(|()| fs::rename(&path, rotated_path(&path)));
            if let Err(e) = rotated {
                crate::log::warning("events", &format!("cannot rotate {}: {e}", path.display()));
            }
        }
        append(&path, &lines)?;
        digest.catch_up(root);
        digest.save_if_behind(root);
        Ok(finishes)
    })
}

fn run_hook(
    root: &Path,
    cfg: Option<&Config>,
    worker: &Worker,
    event_kind: &str,
    exit_code: Option<i64>,
    report: &str,
) {
    let loaded;
    let cfg = match cfg {
        Some(cfg) => cfg,
        None => match Config::load(root) {
            Ok(cfg) => {
                loaded = cfg;
                &loaded
            }
            Err(_) => return,
        },
    };
    let command = cfg.notifications.on_worker_finish.trim();
    if command.is_empty() {
        return;
    }
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(command)
        .env("MX_WORKER_NAME", &*worker.name)
        .env("MX_WORKER_STATUS", &*worker.status)
        .env("MX_WORKER_DIR", worker.dir.as_os_str())
        // An environment value cannot hold a NUL; the length is bounded by
        // `latest_report`.
        .env("MX_WORKER_REPORT", report.replace('\0', ""))
        .env("MX_WORKER_EVENT", event_kind)
        .env("MX_PROJECT", root)
        .env("MX_WORKER_INCARNATION", incarnation_id(worker))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(code) = exit_code {
        cmd.env("MX_WORKER_EXIT_CODE", code.to_string());
    }
    match cmd.spawn() {
        Ok(mut child) => {
            // Reap the child without blocking the status write or holding a
            // registry lock while the user's command runs.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => crate::log::warning(
            "notifications",
            &format!(
                "could not start on_worker_finish hook for `{}`: {}",
                display_safe(&worker.name, false),
                display_safe(&e.to_string(), false)
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    /// The digest a process that starts now would build.
    fn fresh(root: &Path) -> Digest {
        let mut digest = Digest::read(root);
        digest.catch_up(root);
        digest
    }

    fn status_of(digest: &Digest, name: &str) -> Option<String> {
        digest.workers.get(name).map(|last| last.status.clone())
    }

    fn seqs(events: &[Event]) -> Vec<u64> {
        events.iter().map(|event| event.seq).collect()
    }

    /// Record `status` for `worker`.
    fn note(root: &Path, worker: &mut Worker, status: &str) {
        let before = std::mem::replace(&mut worker.status, status.into());
        record_transition(root, worker, &before, Some(&Config::default()));
    }

    #[test]
    fn a_rotation_keeps_the_numbers_and_the_last_status_of_every_worker() {
        let root = crate::util::TempRoot::new("events-rotate");
        let path = events_path(&root);
        let mut kept = sample("kept", 1);
        super::super::save(&root, &kept).unwrap();
        note(&root, &mut kept, "done");
        // Fill the log past its limit with events of a forgotten worker.
        let pad = "x".repeat(1 << 20);
        let mut filler = String::new();
        for seq in 3..8 {
            let _ = writeln!(
                filler,
                "{{\"seq\":{seq},\"ts\":9,\"name\":\"gone\",\"status\":\"done\",\"report\":\"{pad}\"}}"
            );
        }
        append(&path, &filler).unwrap();
        let mut watcher = end_of_log(&root);
        assert_eq!(watcher.seq, 7);

        let mut other = sample("other", 1);
        note(&root, &mut other, "waiting");
        assert!(rotated_path(&path).exists(), "the log did not rotate");
        assert_eq!(seqs(&read_since(&root, &mut watcher)), [8]);
        // The event that is only in the digest now still counts.
        note(&root, &mut kept, "done");
        assert_eq!(seqs(&read_since(&root, &mut watcher)), [0u64; 0]);
        let digest = fresh(&root);
        assert_eq!(status_of(&digest, "kept").as_deref(), Some("done"));
        assert_eq!(status_of(&digest, "gone"), None);
        // A replay reads on across the two files.
        let replay = read_since(&root, &mut Position::after(1));
        assert_eq!(seqs(&replay), [2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn a_torn_log_and_a_lost_digest_repair_themselves() {
        let root = crate::util::TempRoot::new("events-torn");
        let path = events_path(&root);
        let mut worker = sample("w", 1);
        note(&root, &mut worker, "waiting");
        // One whole event that lacks its newline, then a fragment.
        let line = render_event(2, 5, "worker.status", &worker, "", "", Origin::Status);
        append(&path, &line.replace("waiting", "paused")).unwrap();
        note(&root, &mut worker, "running");
        append(&path, "{\"seq\":4,\"na").unwrap();
        note(&root, &mut worker, "done");
        let _ = fs::remove_file(state_path(&root));
        let events = read_since(&root, &mut Position::after(0));
        let statuses: Vec<&str> = events.iter().map(|e| e.status.as_str()).collect();
        assert_eq!(statuses, ["waiting", "paused", "running", "done"]);
        assert_eq!(seqs(&events), [1, 2, 3, 4]);
        assert_eq!(status_of(&fresh(&root), "w").as_deref(), Some("done"));
        // A cut-off or foreign state file is no state file.
        let mut digest = fresh(&root);
        digest.save(&root, false).unwrap();
        let text = fs::read_to_string(state_path(&root)).unwrap();
        assert!(Digest::parse(&text).is_some());
        assert!(Digest::parse(text.trim_end_matches("end\n")).is_none());
        assert!(Digest::parse("").is_none());
    }

    /// The event lock could not be taken when the record was saved: the next
    /// refresh finds the record ahead of the log and records the event.
    #[test]
    fn a_refresh_records_the_event_that_a_save_could_not() {
        let root = crate::util::TempRoot::new("events-lost");
        let mut worker = sample("w", 1);
        super::super::save(&root, &worker).unwrap();
        let lock = lock_path(&root);
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();
        worker.status = "done".into();
        super::super::save(&root, &worker).unwrap();
        fs::remove_dir(&lock).unwrap();
        assert_eq!(end_of_log(&root).seq, 1);

        // A list from before the change is not news.
        let old = [sample("w", 1)];
        observe(&root, &old, &[(0, "running".into())], None);
        assert_eq!(end_of_log(&root).seq, 1);
        for _ in 0..2 {
            let now = [worker.clone()];
            observe(&root, &now, &[(0, "done".into())], None);
        }
        let events = read_since(&root, &mut Position::after(1));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, "done");
        assert_eq!(events[0].kind, "worker.finished");
    }
}
