//! Worker lifecycle event log and finish hook.
//!
//! Every worker status transition is appended as one compact JSON line to
//! `<state dir>/events.jsonl`. The log is the source `mx worker watch` tails,
//! which is what lets `--since` replay transitions that happened while the
//! caller was busy elsewhere. The same transition path runs the configured
//! `[notifications] on_worker_finish` command once per finished incarnation.
//!
//! Transitions are deduplicated against the last event recorded for the same
//! incarnation. Refresh synthesizes `exited` in memory without persisting it,
//! so the same synthetic transition is observed on every refresh tick; the log
//! check is what keeps it one event (and one hook run) instead of one per tick.

use crate::config::Config;
use crate::registry::{Json, Worker};
use crate::util::{
    O_NOFOLLOW, display_safe, ensure_dir, now_secs, outbox_path_into, project_state_dir,
};
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Largest event log read into memory in one scan. The log is append-only;
/// past this size the most recent bytes are what `--since` and dedup need.
const MAX_LOG_BYTES: u64 = 16 << 20;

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
    pub raw: String,
}

pub(crate) fn events_path(root: &Path) -> PathBuf {
    project_state_dir(root).join("events.jsonl")
}

fn lock_path(root: &Path) -> PathBuf {
    project_state_dir(root).join("events.lock")
}

fn read_log_text(root: &Path) -> String {
    let path = events_path(root);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return String::new();
    };
    if !meta.file_type().is_file() {
        return String::new();
    }
    if meta.len() <= MAX_LOG_BYTES {
        return fs::read(&path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
    }
    let Ok(mut file) = fs::File::open(&path) else {
        return String::new();
    };
    let start = meta.len().saturating_sub(MAX_LOG_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.take(MAX_LOG_BYTES).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    // The tail may start mid-line; drop that fragment.
    match text.find('\n') {
        Some(pos) if start > 0 => text[pos + 1..].to_string(),
        _ => text,
    }
}

fn json_field<'a>(items: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    items.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn parse_line(line: &str) -> Option<Event> {
    let value = Json::parse(line).ok()?;
    let items = value.as_object()?;
    let u64_field = |key: &str| json_field(items, key).and_then(Json::as_u64);
    let string_field = |key: &str| {
        json_field(items, key)
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let seq = u64_field("seq")?;
    let ts = u64_field("ts").unwrap_or(0);
    let exit_code = match json_field(items, "exit_code") {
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
        raw: line.trim_end_matches(['\r', '\n']).to_string(),
    })
}

/// Parse every valid event line in `text`, in file order.
pub(crate) fn parse_events(text: &str) -> Vec<Event> {
    text.lines().filter_map(parse_line).collect()
}

/// Current highest sequence number in the log (0 when empty).
pub(crate) fn last_seq(root: &Path) -> u64 {
    parse_events(&read_log_text(root))
        .into_iter()
        .map(|e| e.seq)
        .max()
        .unwrap_or(0)
}

/// Events with `seq > after_seq`, in order.
pub(crate) fn events_after(root: &Path, after_seq: u64) -> Vec<Event> {
    let mut events: Vec<Event> = parse_events(&read_log_text(root))
        .into_iter()
        .filter(|e| e.seq > after_seq)
        .collect();
    events.sort_by_key(|e| e.seq);
    events
}

fn incarnation_key(worker: &Worker) -> String {
    format!(
        "{}|{}|{}",
        worker.session, worker.created, worker.incarnation
    )
}

fn latest_report(worker: &Worker) -> String {
    let path = outbox_path_into(&worker.name, &worker.dir);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return String::new();
    };
    if !meta.file_type().is_file() {
        return String::new();
    }
    const CAP: u64 = 1 << 20;
    let Ok(mut file) = fs::File::open(&path) else {
        return String::new();
    };
    let len = meta.len();
    let mut bytes = Vec::new();
    if len > CAP {
        if file.seek(SeekFrom::Start(len - CAP)).is_err() {
            return String::new();
        }
    }
    if file.take(CAP).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines().rev() {
        let Ok(Json::Object(items)) = Json::parse(line) else {
            continue;
        };
        if json_field(&items, "kind").and_then(Json::as_str) != Some("result") {
            continue;
        }
        return json_field(&items, "summary")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_string();
    }
    String::new()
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
    crate::registry::lock_file(&file)
        .map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    Ok(EventLock { _file: file })
}

fn append_event(root: &Path, line: &str) -> Result<(), String> {
    let path = events_path(root);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut bytes = String::with_capacity(line.len() + 1);
    bytes.push_str(line);
    bytes.push('\n');
    file.write_all(bytes.as_bytes())
        .map_err(|e| format!("cannot append to {}: {e}", path.display()))?;
    let _ = file.sync_data();
    Ok(())
}

fn render_event(
    seq: u64,
    ts: u64,
    kind: &str,
    worker: &Worker,
    prev_status: &str,
    exit_code: Option<i64>,
    report: &str,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(256);
    let _ = write!(out, "{{\"seq\":{seq},\"event\":");
    crate::registry::json_string_into(&mut out, kind);
    out.push_str(",\"name\":");
    crate::registry::json_string_into(&mut out, &worker.name);
    out.push_str(",\"status\":");
    crate::registry::json_string_into(&mut out, &worker.status);
    out.push_str(",\"prev_status\":");
    crate::registry::json_string_into(&mut out, prev_status);
    out.push_str(",\"exit_code\":");
    match exit_code {
        Some(code) => {
            let _ = write!(out, "{code}");
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"report\":");
    crate::registry::json_string_into(&mut out, report);
    out.push_str(",\"dir\":");
    crate::registry::json_string_into(&mut out, &worker.dir.to_string_lossy());
    out.push_str(",\"harness\":");
    crate::registry::json_string_into(&mut out, &worker.harness);
    out.push_str(",\"incarnation\":");
    crate::registry::json_string_into(&mut out, &incarnation_key(worker));
    let _ = write!(out, ",\"ts\":{ts}}}");
    out
}

/// Record a status transition for `worker`. `prev_status` is the status the
/// caller observed before the write (empty for a newly created record);
/// `None` for `cfg` loads the config to find the finish hook.
///
/// Deduplicated against the last event for the same incarnation, so a
/// refresh pass that re-observes a synthetic `exited` transition adds nothing
/// and runs no hook twice. Failures are logged and never fail the state write
/// that triggered them.
pub(crate) fn record_transition(
    root: &Path,
    worker: &Worker,
    prev_status: &str,
    cfg: Option<&Config>,
) {
    let key = incarnation_key(worker);
    let result = (|| -> Result<Option<(String, Option<i64>, String)>, String> {
        let _lock = acquire_lock(root)?;
        let events = parse_events(&read_log_text(root));
        let max_seq = events.iter().map(|e| e.seq).max().unwrap_or(0);
        let last = events
            .iter()
            .rev()
            .find(|e| e.name == *worker.name && e.incarnation == key);
        if last.is_some_and(|e| e.status == *worker.status) {
            return Ok(None);
        }
        let effective_prev = last
            .map(|e| e.status.as_str())
            .unwrap_or(prev_status);
        let finished = crate::registry::is_finished_status(&worker.status);
        let kind = if finished {
            "worker.finished"
        } else if last.is_none() && prev_status.is_empty() {
            "worker.spawned"
        } else {
            "worker.status"
        };
        let exit_code = match &*worker.status {
            "done" => Some(0),
            "error" => Some(1),
            _ => None,
        };
        let report = if finished {
            latest_report(worker)
        } else {
            String::new()
        };
        let seq = max_seq.saturating_add(1);
        let ts = now_secs();
        let line = render_event(
            seq,
            ts,
            kind,
            worker,
            effective_prev,
            exit_code,
            &report,
        );
        append_event(root, &line)?;
        let fire = kind == "worker.finished"
            && !crate::registry::is_finished_status(effective_prev);
        Ok(fire.then(|| {
            (
                kind.to_string(),
                exit_code,
                report.clone(),
            )
        }))
    })();
    match result {
        Ok(Some((kind, exit_code, report))) => {
            run_hook(root, cfg, worker, &kind, exit_code, &report);
        }
        Ok(None) => {}
        Err(e) => crate::log::warning(
            "events",
            &format!(
                "could not record lifecycle event for `{}`: {}",
                display_safe(&worker.name, false),
                display_safe(&e, false)
            ),
        ),
    }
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
        .env("MX_WORKER_REPORT", report)
        .env("MX_WORKER_EVENT", event_kind)
        .env("MX_PROJECT", root)
        .env("MX_WORKER_INCARNATION", incarnation_key(worker))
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
