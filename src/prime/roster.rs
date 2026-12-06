//! Roster loading: parse the Prime CLI JSON, merge the resident and catalog
//! views, and cache the snapshot for status ticks.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::Harness;
use crate::registry::Json;

use super::run_child::{canonical, run_json};
use super::snapshot::{SessionRow, Snapshot};

const SNAPSHOT_TTL: Duration = Duration::from_secs(2);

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
        let session_file = std::path::PathBuf::from(session_file);
        // Canonicalize once here so the per-row comparisons in `row_for`,
        // `merge_rows` and `discover` never touch the filesystem again.
        let session_file_canon = canonical(&session_file);
        let cwd = std::path::PathBuf::from(
            field(fields, "cwd").and_then(Json::as_str).unwrap_or(""),
        );
        let cwd_canon = canonical(&cwd);
        rows.push(SessionRow {
            session_id: session_id.to_string(),
            session_file,
            active_session_id,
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
    let mut by_canon: HashMap<std::path::PathBuf, usize> = HashMap::with_capacity(rows.len());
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
    Snapshot::new(
        rows,
        if errors.is_empty() {
            None
        } else {
            Some(errors.join("; "))
        },
        resident_ready,
    )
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