//! Prime Agent session discovery and lifecycle helpers.
//!
//! Prime Agent keeps the conversation in a JSONL transcript, while the daemon
//! uses a short-lived `activeSessionId` to route commands to the resident
//! worker. Only the transcript file and its `sessionId` are durable, so those
//! are the only Prime identity mx stores in a worker record. This module is the
//! single place that talks to the Prime CLI and translates its roster into the
//! statuses mx understands.

use crate::config::Harness;
use crate::registry::{Json, Worker};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CLI_TIMEOUT: Duration = Duration::from_secs(2);
/// How often a running child is reaped while waiting for it to exit. The old
/// 20 ms granularity added up to 20 ms of latency to every roster command that
/// finishes just after a poll; 2 ms keeps the dashboard responsive without a
/// busy spin (the loop sleeps only while the child is still running).
const POLL_INTERVAL: Duration = Duration::from_millis(2);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound on the best-effort stderr read after a timeout kill. The group
/// kill closes the pipe in the common case, so this only matters for a helper
/// that escaped the group (setsid); it must stay short so the refresh thread
/// is never held past the deadline.
const STDERR_JOIN_BUDGET: Duration = Duration::from_millis(200);
const SNAPSHOT_TTL: Duration = Duration::from_secs(2);
/// Creation-time tolerance. A session file can be written just before tmux
/// records the worker, and discovery may observe it several seconds later.
const CREATED_BEFORE: u64 = 5;
const CREATED_AFTER: u64 = 60;

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub session_id: String,
    pub session_file: PathBuf,
    pub active_session_id: Option<String>,
    /// The raw `cwd` as the daemon reported it. Production compares
    /// `cwd_canon`; the unit tests pin the parsed value.
    #[allow(dead_code)]
    pub cwd: PathBuf,
    pub lifecycle: String,
    pub activity: String,
    pub is_streaming: bool,
    pub attached_clients: u64,
    pub created: Option<String>,
    /// True for a row returned by `sessions --json`, which is a resident
    /// daemon worker. `list --all --json` also includes saved/archived rows.
    pub resident: bool,
    /// `session_file` canonicalized once at parse time. Identity matching and
    /// roster merging compare this instead of re-running `canonicalize` (two
    /// syscalls) for every resident x catalog pair on every load.
    pub session_file_canon: PathBuf,
    /// `cwd` canonicalized once at parse time so discovery does not canonicalize
    /// the same row directory on every spawn poll.
    pub cwd_canon: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub rows: Vec<SessionRow>,
    /// Set when one of the roster commands failed. Callers keep the tmux
    /// status instead of inventing a Prime status from an empty snapshot.
    pub error: Option<String>,
    /// True when `sessions --json` was read successfully. `kill` only needs
    /// this half of the roster (resident routing ids), so a failing catalog
    /// command must not block a stop.
    pub resident_ready: bool,
    /// Rows indexed by durable identity, built once at parse time. Without it
    /// every `row_for_identity` call (one per Prime worker per 2s tick) walked
    /// the whole roster and allocated a `Vec<&SessionRow>`. Both keys map to
    /// the same row when a resident/catalog merge produced one identity.
    index: HashMap<IdentityKey, usize>,
}

/// A durable row key. A worker may carry only one of the two, so identity
/// resolution looks up whichever it has and the index answers in O(1).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct IdentityKey {
    session_id: Option<String>,
    session_file_canon: Option<PathBuf>,
}

impl IdentityKey {
    fn by_id(id: &str) -> Self {
        Self {
            session_id: Some(id.to_string()),
            session_file_canon: None,
        }
    }

    fn by_file(canon: &Path) -> Self {
        Self {
            session_id: None,
            session_file_canon: Some(canon.to_path_buf()),
        }
    }
}

/// Build the identity index for a finished roster. Called once per load.
fn build_index(rows: &[SessionRow]) -> HashMap<IdentityKey, usize> {
    let mut index = HashMap::with_capacity(rows.len() * 2);
    for (i, row) in rows.iter().enumerate() {
        index.insert(IdentityKey::by_id(&row.session_id), i);
        index.insert(IdentityKey::by_file(&row.session_file_canon), i);
    }
    index
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discovery {
    Found {
        session_id: String,
        session_file: PathBuf,
    },
    Ambiguous,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimeStatus {
    Running,
    Waiting,
    Paused,
    Exited,
}

impl PrimeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PrimeStatus::Running => "running",
            PrimeStatus::Waiting => "waiting",
            PrimeStatus::Paused => "paused",
            PrimeStatus::Exited => "exited",
        }
    }
}

pub fn has_identity(worker: &Worker) -> bool {
    worker.prime_session_id.is_some() || worker.prime_session_file.is_some()
}

impl Snapshot {
    /// Resolve the row that belongs to a worker using only durable identity.
    /// An active id is never treated as a session identity.
    pub fn row_for(&self, worker: &Worker) -> Option<&SessionRow> {
        self.row_for_identity(
            worker.prime_session_id.as_deref(),
            worker.prime_session_file.as_deref(),
        )
    }

    pub fn row_for_identity(
        &self,
        session_id: Option<&str>,
        session_file: Option<&Path>,
    ) -> Option<&SessionRow> {
        if session_id.is_none() && session_file.is_none() {
            return None;
        }
        // The worker's file is not a parsed row, so canonicalize it once here
        // rather than once per row; the row side is already cached.
        let target_canon = session_file.map(canonical);
        // Two O(1) lookups instead of a full-roster scan plus a Vec alloc.
        let mut found: Vec<usize> = Vec::with_capacity(2);
        if let Some(id) = session_id {
            if let Some(&i) = self.index.get(&IdentityKey::by_id(id)) {
                found.push(i);
            }
        }
        if let Some(target) = target_canon.as_ref() {
            if let Some(&i) = self.index.get(&IdentityKey::by_file(target)) {
                if !found.contains(&i) {
                    found.push(i);
                }
            }
        }
        let first = self.rows.get(*found.first()?)?;
        // The roster merges the resident and catalog views of the same
        // conversation. They are one identity when either key agrees, so the
        // duplicate is reduced before ambiguity is judged.
        if found.iter().skip(1).any(|&i| {
            let other = &self.rows[i];
            !(other.session_id == first.session_id
                || other.session_file_canon == first.session_file_canon)
        }) {
            return None;
        }
        Some(first)
    }

    /// The active id is only meaningful for a resident worker. Archived saved
    /// rows can contain a stale value, which must never be used for `stop`.
    pub fn active_session_id(&self, worker: &Worker) -> Option<&str> {
        self.row_for(worker)
            .filter(|row| row.resident)
            .and_then(|row| row.active_session_id.as_deref())
    }

    /// Associate a worker launched without identity with exactly one session.
    /// The cwd and creation window narrow the roster; ids already claimed by
    /// another mx worker are excluded. More than one candidate stays
    /// ambiguous rather than guessing between two conversations.
    pub fn discover(
        &self,
        worker: &Worker,
        reference_secs: u64,
        claimed: &HashSet<String>,
    ) -> Discovery {
        let worker_dir = canonical(&worker.dir);
        let mut candidates: Vec<&SessionRow> = Vec::new();
        for row in &self.rows {
            if !row.resident {
                continue;
            }
            if row.cwd_canon != worker_dir {
                continue;
            }
            if claimed.contains(&row.session_id)
                || claimed.contains(&row.session_file.to_string_lossy().to_string())
            {
                continue;
            }
            let Some(created) = row.created.as_deref().and_then(parse_rfc3339_secs) else {
                continue;
            };
            if created < reference_secs.saturating_sub(CREATED_BEFORE)
                || created > reference_secs.saturating_add(CREATED_AFTER)
            {
                continue;
            }
            if !candidates
                .iter()
                .any(|existing| existing.session_id == row.session_id)
            {
                candidates.push(row);
            }
        }
        match candidates.as_slice() {
            [] => Discovery::None,
            [row] => Discovery::Found {
                session_id: row.session_id.clone(),
                session_file: row.session_file.clone(),
            },
            _ => Discovery::Ambiguous,
        }
    }

    /// Prime status plus the tmux fallback for a worker without a resolvable
    /// roster row.
    pub fn status_for(&self, worker: &Worker, pane_live: bool) -> Option<PrimeStatus> {
        let row = self.row_for(worker)?;
        Some(status_for_row(row, pane_live))
    }
}

pub fn status_for_row(row: &SessionRow, pane_live: bool) -> PrimeStatus {
    if row.lifecycle == "archived" || row.lifecycle == "crash" {
        return PrimeStatus::Paused;
    }
    if row.resident {
        if row.activity == "working" || row.is_streaming {
            return PrimeStatus::Running;
        }
        return PrimeStatus::Waiting;
    }
    if pane_live {
        PrimeStatus::Waiting
    } else {
        PrimeStatus::Exited
    }
}

/// Parse the `sessions --json` / `list --all --json` envelope. Rows without a
/// durable id or file are skipped: they cannot be addressed safely later.
pub fn parse_sessions(text: &str) -> Result<Vec<SessionRow>, String> {
    parse_rows(text, true)
}

pub fn parse_catalog(text: &str) -> Result<Vec<SessionRow>, String> {
    parse_rows(text, false)
}

fn parse_rows(text: &str, resident: bool) -> Result<Vec<SessionRow>, String> {
    // The roster comes from another process and the parser names the
    // offending character: sanitize the message before it is displayed.
    let value = Json::parse(text).map_err(|e| crate::util::display_safe(&e, false))?;
    let items = match &value {
        Json::Object(fields) => match field(fields, "sessions") {
            Some(Json::Array(items)) => items,
            Some(_) => return Err("`sessions` is not an array".to_string()),
            None => return Err("missing `sessions` array".to_string()),
        },
        Json::Array(items) => items,
        _ => return Err("Prime roster is not a JSON object".to_string()),
    };
    let mut rows = Vec::new();
    for item in items {
        let Json::Object(fields) = item else {
            continue;
        };
        let Some(session_id) = field(fields, "sessionId").and_then(Json::as_str) else {
            continue;
        };
        let Some(session_file) = field(fields, "sessionFile").and_then(Json::as_str) else {
            continue;
        };
        if session_id.trim().is_empty() || session_file.trim().is_empty() {
            continue;
        }
        let active_session_id = field(fields, "activeSessionId")
            .and_then(Json::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        let session_file = PathBuf::from(session_file);
        let cwd = PathBuf::from(field(fields, "cwd").and_then(Json::as_str).unwrap_or(""));
        // Canonicalize once here so the per-row comparisons in `row_for`,
        // `merge_rows` and `discover` never touch the filesystem again.
        let session_file_canon = canonical(&session_file);
        let cwd_canon = canonical(&cwd);
        rows.push(SessionRow {
            session_id: session_id.to_string(),
            session_file,
            active_session_id,
            cwd,
            lifecycle: field(fields, "lifecycle")
                .and_then(Json::as_str)
                .unwrap_or("live")
                .to_string(),
            activity: field(fields, "activity")
                .and_then(Json::as_str)
                .unwrap_or("idle")
                .to_string(),
            is_streaming: field(fields, "isStreaming")
                .and_then(Json::as_bool)
                .unwrap_or(false),
            attached_clients: field(fields, "attachedClients")
                .and_then(Json::as_u64)
                .unwrap_or(0),
            created: field(fields, "created")
                .and_then(Json::as_str)
                .map(str::to_string),
            resident,
            session_file_canon,
            cwd_canon,
        });
    }
    Ok(rows)
}

fn field<'a>(fields: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn merge_rows(resident: Vec<SessionRow>, catalog: Vec<SessionRow>) -> Vec<SessionRow> {
    let mut rows = catalog;
    // Index the catalog by both identity keys so each resident row merges in
    // O(1) instead of scanning every catalog row. `or_insert` keeps the first
    // occurrence, matching the lowest-index semantics of the old linear scan.
    let mut by_id: HashMap<String, usize> = HashMap::with_capacity(rows.len());
    let mut by_canon: HashMap<PathBuf, usize> = HashMap::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        by_id.entry(r.session_id.clone()).or_insert(i);
        by_canon.entry(r.session_file_canon.clone()).or_insert(i);
    }
    for row in resident {
        let id_idx = by_id.get(&row.session_id).copied();
        let canon_idx = by_canon.get(&row.session_file_canon).copied();
        // The old scan returned the first row matching either key: the lowest
        // index among the two lookups.
        let found = match (id_idx, canon_idx) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let Some(idx) = found {
            // The resident row is fresher for routing and activity. Keep
            // catalog-only metadata when the resident row omitted it.
            let created = rows[idx].created.clone().or_else(|| row.created.clone());
            // Drop the replaced row's stale keys before re-keying.
            by_id.remove(&rows[idx].session_id);
            by_canon.remove(&rows[idx].session_file_canon);
            rows[idx] = row;
            rows[idx].created = created;
            by_id.insert(rows[idx].session_id.clone(), idx);
            by_canon.insert(rows[idx].session_file_canon.clone(), idx);
        } else {
            let idx = rows.len();
            by_id.insert(row.session_id.clone(), idx);
            by_canon.insert(row.session_file_canon.clone(), idx);
            rows.push(row);
        }
    }
    rows
}

/// One roster command's outcome: the parsed rows plus the error to surface, if
/// the command failed or its output did not parse.
type RosterResult = (Vec<SessionRow>, Option<String>);

fn load_sessions(harness: &Harness) -> RosterResult {
    match run_json(harness, &["sessions", "--json"]) {
        Ok(text) => match parse_sessions(&text) {
            Ok(rows) => (rows, None),
            Err(e) => (
                Vec::new(),
                Some(format!(
                    "sessions: {}",
                    crate::util::display_safe(&e, false)
                )),
            ),
        },
        Err(e) => (
            Vec::new(),
            Some(format!(
                "sessions: {}",
                crate::util::display_safe(&e, false)
            )),
        ),
    }
}

fn load_catalog(harness: &Harness) -> RosterResult {
    match run_json(harness, &["list", "--all", "--json"]) {
        Ok(text) => match parse_catalog(&text) {
            Ok(rows) => (rows, None),
            Err(e) => (
                Vec::new(),
                Some(format!("list: {}", crate::util::display_safe(&e, false))),
            ),
        },
        Err(e) => (
            Vec::new(),
            Some(format!("list: {}", crate::util::display_safe(&e, false))),
        ),
    }
}

/// Load a fresh roster snapshot. Both commands are attempted: `sessions`
/// supplies resident routing ids and activity, while `list --all` supplies the
/// archived lifecycle. One failing command does not discard the other's rows.
///
/// The two CLI calls run concurrently so the worst case is a single
/// `CLI_TIMEOUT` instead of two back to back.
pub fn load(harness: &Harness) -> Snapshot {
    let (sessions, sessions_err, catalog, catalog_err) = std::thread::scope(|scope| {
        let sessions = scope.spawn(|| load_sessions(harness));
        let catalog = scope.spawn(|| load_catalog(harness));
        // A panicking worker must not wedge the dashboard: fall back to the
        // empty, errored shape the sequential version produced.
        let (sessions, sessions_err) = sessions.join().unwrap_or((Vec::new(), None));
        let (catalog, catalog_err) = catalog.join().unwrap_or((Vec::new(), None));
        (sessions, sessions_err, catalog, catalog_err)
    });
    let mut errors = Vec::new();
    if let Some(e) = sessions_err {
        errors.push(e);
    }
    if let Some(e) = catalog_err {
        errors.push(e);
    }
    let resident_ready = !errors.iter().any(|e| e.starts_with("sessions:"));
    let rows = merge_rows(sessions, catalog);
    let index = build_index(&rows);
    Snapshot {
        rows,
        error: if errors.is_empty() {
            None
        } else {
            Some(errors.join("; "))
        },
        resident_ready,
        index,
    }
}

thread_local! {
    static CACHE: RefCell<HashMap<String, (Instant, Arc<Snapshot>)>> = RefCell::new(HashMap::new());
    static LAST_WARNING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Cached roster for status ticks. A TUI refresh every two seconds must not
/// spawn two CLI processes per worker. The `Arc` is handed out instead of a
/// deep clone: every caller only reads the snapshot.
pub fn snapshot(harness: &Harness) -> Arc<Snapshot> {
    let key = harness.command.trim().to_string();
    if let Some((_, cached)) = CACHE.with(|cache| {
        cache
            .borrow()
            .get(&key)
            .filter(|(at, _)| at.elapsed() < SNAPSHOT_TTL)
            .cloned()
    }) {
        return cached;
    }
    let loaded = Arc::new(load(harness));
    CACHE.with(|cache| {
        cache
            .borrow_mut()
            .insert(key, (Instant::now(), Arc::clone(&loaded)));
    });
    loaded
}

/// Bypass the two-second cache. Spawn discovery polls every 250 ms and must
/// observe a session that appeared after the previous call.
pub fn snapshot_fresh(harness: &Harness) -> Arc<Snapshot> {
    let loaded = Arc::new(load(harness));
    CACHE.with(|cache| {
        cache.borrow_mut().insert(
            harness.command.trim().to_string(),
            (Instant::now(), Arc::clone(&loaded)),
        );
    });
    loaded
}

/// Continuous roster failures produce one user-visible warning per process,
/// not one per dashboard tick.
pub fn warning_once(snapshot: &Snapshot) -> Option<String> {
    let current = snapshot.error.clone();
    LAST_WARNING.with(|last| {
        let mut last = last.borrow_mut();
        if current == *last {
            return None;
        }
        *last = current.clone();
        current.map(|e| {
            format!(
                "Prime Agent session roster unavailable: {}",
                crate::util::display_safe(&e, false)
            )
        })
    })
}

/// Stop the resident worker hosting a saved session. The daemon and its other
/// sessions are shared with the user, so mx never calls the global `shutdown`.
pub fn stop(harness: &Harness, active_session_id: &str) -> Result<(), String> {
    let output = run_child(
        command_for(harness, &["stop", active_session_id]),
        STOP_TIMEOUT,
    )?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "prime-agent stop {} failed: {}",
        crate::util::display_safe(active_session_id, false),
        crate::util::display_safe(&output_message(&output), false)
    ))
}

struct ChildOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

fn output_message(output: &ChildOutput) -> String {
    let stderr = output.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    let stdout = output.stdout.trim();
    if !stdout.is_empty() {
        return stdout.to_string();
    }
    format!("exit status {}", output.status)
}

fn command_for(harness: &Harness, args: &[&str]) -> Command {
    let binary = harness.command.trim().trim_matches('"').trim_matches('\'');
    let mut command = Command::new(binary);
    // Run the CLI in its own process group so a timeout can kill helpers it
    // spawned (a resident daemon, a helper) that inherited our stdout/stderr.
    // A bare child.kill() leaves those holding the pipe open, so the reader
    // threads never reach EOF and join() below hangs the refresh thread.
    command.process_group(0);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn run_json(harness: &Harness, args: &[&str]) -> Result<String, String> {
    let output = run_child(command_for(harness, args), CLI_TIMEOUT)?;
    if !output.status.success() {
        return Err(output_message(&output));
    }
    Ok(output.stdout)
}

/// `std::process::Command::output` has no timeout. A stuck TUI/daemon client
/// must not freeze the dashboard, so poll the child and kill it at the deadline.
fn run_child(mut command: Command, timeout: Duration) -> Result<ChildOutput, String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot run Prime Agent CLI: {}", e))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "cannot read Prime Agent stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "cannot read Prime Agent stderr".to_string())?;
    let stdout_reader = std::thread::spawn(move || read_all(stdout));
    let stderr_reader = std::thread::spawn(move || read_all(stderr));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(POLL_INTERVAL);
            }
            Ok(None) => {
                // Kill the whole group, not just the direct child: a helper
                // that inherited our stdout/stderr would otherwise keep the
                // pipe open, so the readers never see EOF and the join below
                // blocks forever (the refresh-thread hang). The group kill
                // closes those write ends; the bounded stderr read below can
                // never outlive the deadline.
                kill_process_group(child.id());
                let _status = child
                    .wait()
                    .map_err(|e| format!("cannot wait for Prime Agent CLI: {}", e))?;
                let stderr = join_within(stderr_reader, STDERR_JOIN_BUDGET);
                drop(stdout_reader);
                return Err(format!(
                    "Prime Agent CLI timed out after {}s{}",
                    timeout.as_secs(),
                    if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {}", crate::util::display_safe(stderr.trim(), false))
                    }
                ));
            }
            Err(e) => return Err(format!("cannot poll Prime Agent CLI: {}", e)),
        }
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(ChildOutput {
        status,
        stdout,
        stderr,
    })
}

fn read_all(mut reader: impl Read) -> String {
    let mut buffer = Vec::new();
    let _ = reader.read_to_end(&mut buffer);
    String::from_utf8_lossy(&buffer).to_string()
}

/// Join a reader thread without ever blocking past `budget`. Returns whatever
/// was read, or an empty string if the thread is still wedged (a grandchild
/// that escaped the process group and still holds the pipe). The abandoned
/// thread is detached; it exits on its own once the pipe finally closes.
fn join_within(handle: std::thread::JoinHandle<String>, budget: Duration) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(handle.join().unwrap_or_default());
    });
    rx.recv_timeout(budget).unwrap_or_default()
}

/// SIGKILL the process group led by `pid` (the child was started with
/// `process_group(0)`, so its pgid equals its pid). Negative pid targets the
/// whole group. No libc dependency: the one symbol is declared here.
#[cfg(target_os = "linux")]
fn kill_process_group(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: core::ffi::c_int, sig: core::ffi::c_int) -> core::ffi::c_int;
    }
    const SIGKILL: core::ffi::c_int = 9;
    unsafe {
        kill(-(pid as core::ffi::c_int), SIGKILL);
    }
}

#[cfg(not(target_os = "linux"))]
fn kill_process_group(_pid: u32) {
    // Best effort on non-Linux: the bounded join still prevents a hang.
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Parse the timestamp Prime writes (`2026-11-12T20:58:32.810Z`). Date math is
/// enough for a creation window and avoids pulling in a date dependency.
fn parse_rfc3339_secs(text: &str) -> Option<u64> {
    let (date, rest) = text.split_once('T')?;
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    if date.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time = rest.trim_end_matches('Z');
    // A non-UTC offset must be applied, not ignored: dropping it made a
    // session created at 22:00+02:00 look two hours newer than it is and
    // could push it outside the discovery window.
    //
    // Order matters: RFC 3339 puts the fraction *before* the offset
    // (`20:58:32.810-05:00`), so the offset has to be split off first.
    // Stripping the fraction first silently discarded a negative offset.
    let (time, offset) = match time.find(['+', '-']) {
        Some(pos) => {
            let sign = if time.as_bytes()[pos] == b'+' { 1 } else { -1 };
            let offset = sign * parse_offset(&time[pos + 1..])?;
            (time[..pos].to_string(), offset)
        }
        None => (time.to_string(), 0),
    };
    let time = time.split('.').next()?;
    let mut time = time.split(':');
    let hour: i64 = time.next()?.parse().ok()?;
    let minute: i64 = time.next()?.parse().ok()?;
    let second: i64 = time.next()?.parse().ok()?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days.checked_mul(86_400)? + hour * 3_600 + minute * 60 + second - offset;
    u64::try_from(seconds).ok()
}

/// Seconds east of UTC for an RFC 3339 offset body: "02:00", "0200" or "02".
fn parse_offset(body: &str) -> Option<i64> {
    // Validate the shape instead of collecting digits from anywhere in the
    // string: filtering let `+aa11` through as an eleven-hour shift and
    // accepted `+02:00junk` as +02:00.
    if !body.is_ascii() {
        return None;
    }
    let (hours, minutes) = match body.len() {
        2 => (body, ""),
        4 => (&body[..2], &body[2..]),
        5 if body.as_bytes()[2] == b':' => (&body[..2], &body[3..]),
        _ => return None,
    };
    if !hours.bytes().all(|b| b.is_ascii_digit()) || !minutes.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = if minutes.is_empty() {
        0
    } else {
        minutes.parse().ok()?
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(hours * 3_600 + minutes * 60)
}

// Howard Hinnant's civil-date conversion, with 1970-01-01 as day zero.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Health;

    fn row_json(id: &str, file: &str, cwd: &str, created: &str) -> String {
        format!(
            r#"{{"sessionId":"{id}","sessionFile":"{file}","activeSessionId":"active-{id}","cwd":"{cwd}","lifecycle":"live","activity":"idle","isStreaming":false,"attachedClients":0,"created":"{created}","workerPid":42,"firstMessage":"hello"}}"#
        )
    }

    fn worker(dir: &str, created: u64) -> Worker {
        Worker {
            name: "p".into(),
            harness: "prime".into(),
            task: "".into(),
            dir: PathBuf::from(dir).into(),
            session: "mx-p".into(),
            created,
            updated: created,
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
            health: Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    #[test]
    fn roster_parse_errors_are_single_line() {
        // The roster JSON comes from a subprocess and the parser names the
        // offending character verbatim, so a newline in that text would forge
        // an extra line in whatever surface prints the snapshot warning.
        let err = parse_sessions("{\"sessions\": \"\\u0\n\n\nx\"}").unwrap_err();
        assert!(!err.contains('\n'), "parse error kept a newline: {err:?}");
        assert!(!err.contains('\x1b'), "parse error kept an escape: {err:?}");
        assert!(err.contains("invalid unicode escape"), "{err:?}");
        let err = parse_catalog("{\"sessions\": \"\\u0\x1b]0;owned\x07\"}").unwrap_err();
        assert!(!err.contains('\n'), "parse error kept a newline: {err:?}");
        assert!(!err.contains('\x1b'), "parse error kept an escape: {err:?}");
        assert!(!err.contains('\x07'), "parse error kept a bell: {err:?}");
    }

    #[test]
    fn parses_complete_rows_and_optional_fields() {
        let text = format!(
            r#"{{"sessions":[{},{{"sessionId":"s2","sessionFile":"/tmp/s2.jsonl"}},{{"sessionId":"missing-file"}}]}}"#,
            row_json(
                "s1",
                "/tmp/s1.jsonl",
                "/project",
                "2026-11-12T20:58:32.810Z"
            )
        );
        let rows = parse_sessions(&text).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].active_session_id.as_deref(), Some("active-s1"));
        assert_eq!(rows[0].created.as_deref(), Some("2026-11-12T20:58:32.810Z"));
        assert_eq!(rows[1].activity, "idle");
        assert!(rows[1].active_session_id.is_none());
        assert!(rows[1].created.is_none());
    }

    #[test]
    fn rejects_invalid_json_and_missing_envelope() {
        assert!(parse_sessions("not json").is_err());
        assert!(parse_sessions(r#"{"other":[]}"#).is_err());
        assert!(parse_sessions(r#"{"sessions":{}}"#).is_err());
        assert!(parse_sessions("[]").unwrap().is_empty());
    }

    #[test]
    fn converts_non_utc_offsets_in_timestamps() {
        let utc = parse_rfc3339_secs("2026-11-12T20:58:32.810Z").unwrap();
        // Same instant, written with an offset. The fraction sits before the
        // offset in RFC 3339, so stripping it first used to drop the offset.
        assert_eq!(
            parse_rfc3339_secs("2026-11-12T22:58:32.810+02:00").unwrap(),
            utc
        );
        assert_eq!(
            parse_rfc3339_secs("2026-11-12T15:58:32.810-05:00").unwrap(),
            utc
        );
        assert_eq!(
            parse_rfc3339_secs("2026-11-12T22:58:32+02:00").unwrap(),
            utc
        );
        // A malformed offset body is rejected rather than read as UTC.
        assert!(parse_rfc3339_secs("2026-11-12T20:58:32+xx").is_none());
        // Garbage with the right digit count must not be reinterpreted:
        // collecting digits from anywhere read `+aa11` as +11:00.
        assert!(parse_rfc3339_secs("2026-11-12T20:58:32+aa11").is_none());
        assert!(parse_rfc3339_secs("2026-11-12T20:58:32+02:0x").is_none());
        assert!(parse_rfc3339_secs("2026-11-12T20:58:32+02:00junk").is_none());
        assert!(parse_rfc3339_secs("2026-11-12T20:58:32+0260").is_none());
        // The three accepted shapes agree.
        let no_colon = parse_rfc3339_secs("2026-11-12T22:58:32+0200").unwrap();
        assert_eq!(no_colon, utc);
    }

    #[test]
    fn resolves_durable_identity_but_not_an_active_id() {
        let text = format!(
            r#"{{"sessions":[{}]}}"#,
            row_json(
                "s1",
                "/tmp/s1.jsonl",
                "/project",
                "2026-11-12T20:58:32.810Z"
            )
        );
        let rows = parse_sessions(&text).unwrap();
        let snapshot = Snapshot {
            index: build_index(&rows),
            rows,
            error: None,
            resident_ready: true,
        };
        let mut w = worker("/project", 1);
        w.prime_session_id = Some("s1".into());
        w.prime_session_file = Some(PathBuf::from("/tmp/s1.jsonl").into());
        assert_eq!(snapshot.active_session_id(&w), Some("active-s1"));
        w.prime_session_id = Some("active-s1".into());
        w.prime_session_file = None;
        assert!(snapshot.row_for(&w).is_none());
    }

    #[test]
    fn discovery_is_ambiguous_rather_than_guessing() {
        let created = "2026-11-12T20:58:32.000Z";
        let text = format!(
            r#"{{"sessions":[{},{}]}}"#,
            row_json("s1", "/tmp/s1.jsonl", "/project", created),
            row_json("s2", "/tmp/s2.jsonl", "/project", created)
        );
        let rows = parse_sessions(&text).unwrap();
        let snapshot = Snapshot {
            index: build_index(&rows),
            rows,
            error: None,
            resident_ready: true,
        };
        let w = worker("/project", parse_rfc3339_secs(created).unwrap());
        assert_eq!(
            snapshot.discover(&w, w.updated, &HashSet::new()),
            Discovery::Ambiguous
        );
        let claimed: HashSet<String> = ["s1".to_string(), "/tmp/s1.jsonl".to_string()]
            .into_iter()
            .collect();
        assert_eq!(
            snapshot.discover(&w, w.updated, &claimed),
            Discovery::Found {
                session_id: "s2".into(),
                session_file: PathBuf::from("/tmp/s2.jsonl")
            }
        );
        let empty = Snapshot::default();
        assert_eq!(
            empty.discover(&w, w.updated, &HashSet::new()),
            Discovery::None
        );
    }

    #[test]
    fn maps_daemon_activity_to_mx_statuses() {
        let live = |activity: &str, streaming: bool| SessionRow {
            session_id: "s".into(),
            session_file: PathBuf::from("/tmp/s"),
            active_session_id: Some("a".into()),
            cwd: PathBuf::from("/p"),
            lifecycle: "live".into(),
            activity: activity.into(),
            is_streaming: streaming,
            attached_clients: 0,
            created: None,
            resident: true,
            session_file_canon: PathBuf::from("/tmp/s"),
            cwd_canon: PathBuf::from("/p"),
        };
        assert_eq!(
            status_for_row(&live("working", false), false),
            PrimeStatus::Running
        );
        assert_eq!(
            status_for_row(&live("idle", true), false),
            PrimeStatus::Running
        );
        assert_eq!(
            status_for_row(&live("idle", false), false),
            PrimeStatus::Waiting
        );
        let mut archived = live("idle", false);
        archived.resident = false;
        archived.lifecycle = "archived".into();
        assert_eq!(status_for_row(&archived, true), PrimeStatus::Paused);
        let mut saved = live("idle", false);
        saved.resident = false;
        assert_eq!(status_for_row(&saved, false), PrimeStatus::Exited);
    }
}
