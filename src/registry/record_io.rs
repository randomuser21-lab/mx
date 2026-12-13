use super::json::Json;
use super::record::{KNOWN_STATUSES, Worker};
use super::scan::{scan_literal, scan_number, scan_slice, scan_string, scan_string_into};
use crate::util::{display_safe, now_secs, O_NOFOLLOW, O_NONBLOCK};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

/// Derived file name (without extension) for a worker record. Also used for
/// the inbox cursor file so both share the same name mapping.
pub(crate) fn file_stem(name: &str) -> String {
    let mut out = String::new();
    file_stem_into(name, &mut out);
    out
}

// Instrumentation for the feed budget test: how many stems this thread has
// derived since the last reset. Put at the derivation itself so a regression
// that moves the work to another caller cannot hide from the assertion.
#[cfg(test)]
thread_local! {
    static FILE_STEM_DERIVATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_file_stem_derivations() {
    FILE_STEM_DERIVATIONS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn file_stem_derivations() -> u64 {
    FILE_STEM_DERIVATIONS.with(std::cell::Cell::get)
}

/// Append the derived file name (without extension) for `name` to `out`,
/// reusing one buffer across many names instead of allocating a `String` each
/// time. The bytes match [`file_stem`] exactly: the slug, a dash, then the
/// full 64-bit FNV hash as 16 zero-padded lowercase hex digits (32 bits were
/// too easy to collide on for long names).
pub(crate) fn file_stem_into(name: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    #[cfg(test)]
    FILE_STEM_DERIVATIONS.with(|c| c.set(c.get() + 1));
    out.push_str(&crate::util::truncate_slug(name, 40));
    out.push('-');
    let hash = crate::util::fnv1a(name);
    for shift in (0..64).step_by(4).rev() {
        out.push(HEX[((hash >> shift) & 0xf) as usize] as char);
    }
}

/// Read one worker record from an arbitrary path.
///
/// `mx master` walks the global store, where a record's directory — not a
/// project root it is handed — is what it has, so it cannot go through
/// [`list`](super::list). The same symlink and size guards as the registry scan apply.
pub(crate) fn read_record(path: &Path) -> Result<Worker, String> {
    read_worker(path)
}

/// Largest record accepted on read, in bytes: records are written by mx
/// and are a few hundred bytes, so anything larger is hostile or corrupt.
const MAX_RECORD_BYTES: u64 = 1 << 20;


/// Keys this build understands, including the schema `version`. A repeated
/// known key falls through the parser's match arms and is discarded there;
/// it must never be captured as an unknown field (RG-01).
const KNOWN_RECORD_KEYS: &[&str] = &[
    "name",
    "harness",
    "task",
    "dir",
    "session",
    "incarnation",
    "created",
    "updated",
    "status",
    "orchestrator",
    "parent",
    "depth",
    "socket",
    "objective",
    "model",
    "version",
];

/// Unknown `(key, value)` pairs of records parsed in this process, keyed by
/// incarnation identity (`name` + `Worker::incarnation_key` — the identity
/// `store::update` and the status merge already match on), so a same-second
/// successor under the same name/session never inherits its predecessor's
/// preserved fields. RG-01: a record
/// written by a newer mx may carry a field this build does not know, and a
/// rewrite by this build must not silently drop it (it might be a future
/// restrictive field, e.g. a tighter tool policy, and dropping it would
/// widen the worker). The parser remembers the raw pairs here and the
/// writer re-emits them, so every rewrite path that works from a parsed
/// record — `save` after `find`/`list`, the status-channel merge — preserves
/// them without carrying them on the hot-path `Worker` struct. They are
/// recorded only for records this process actually parsed: a freshly
/// constructed worker has no entry and gains no spurious fields, and every
/// parse of an identity replaces its entry (an empty set removes it), so a
/// field deleted on disk does not resurrect on the next rewrite. Entries
/// are only created for records that carry unknown fields, which ordinary
/// records never do.
type PreservedKey = (Box<str>, Box<str>, u64, Box<str>);
type PreservedFields = Arc<Vec<(String, Json)>>;
type PreservedMap = HashMap<PreservedKey, PreservedFields>;
static PRESERVED_UNKNOWN_FIELDS: LazyLock<Mutex<PreservedMap>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn preserved_key(worker: &Worker) -> PreservedKey {
    let (session, created, token) = worker.incarnation_key();
    (worker.name.clone(), session, created, token)
}

fn remember_unknown_fields(worker: &Worker, unknown: Vec<(String, Json)>) {
    let mut map = PRESERVED_UNKNOWN_FIELDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if unknown.is_empty() {
        map.remove(&preserved_key(worker));
    } else {
        map.insert(preserved_key(worker), Arc::new(unknown));
    }
}

/// The unknown fields remembered for this worker's incarnation, if the
/// record this process parsed for it carried any. Used by the writer.
pub(crate) fn preserved_unknown_fields(
    worker: &Worker,
) -> Option<PreservedFields> {
    let map = PRESERVED_UNKNOWN_FIELDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.get(&preserved_key(worker)).cloned()
}

pub(crate) fn read_worker(path: &Path) -> Result<Worker, String> {
    // Records are written by mx and are a few hundred bytes. Refuse a symlink
    // or an oversized file: a hostile checkout could otherwise point a record
    // at /dev/zero or a multi-GB file and hang the 2 s dashboard refresh.
    //
    // Open once with `O_NOFOLLOW`, `fstat` the descriptor and read through
    // it bounded (the status-channel model): there is no check-then-open
    // window in which a swapped-in symlink could be followed, and
    // `take(MAX + 1)` bounds the read on the very same descriptor even if
    // the file grows after the `fstat`.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    if meta.len() > MAX_RECORD_BYTES {
        return Err(format!("record is too large ({} bytes)", meta.len()));
    }
    let mut text = String::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_RECORD_BYTES {
        return Err(format!(
            "record is too large ({} bytes)",
            text.len()
        ));
    }
    read_worker_text(&text, path).map_err(|e| {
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
/// known keys; a scanner that copies only the values it keeps (plus, since
/// RG-01, the raw pairs of any unknown key, remembered for the writer) and
/// skips the rest without materialising them, removes that churn. It validates as it
/// goes (the same escapes, numbers and nesting rules as `Json::parse`) so a
/// truncated or corrupt record is still rejected instead of half-read.
/// Age anchor for a legacy record written before `created` existed: the file's
/// own modification time.
///
/// Reading the clock here (`now_secs`) made the *same* unchanged record parse
/// to a different identity on every pass: `created` is part of
/// [`Worker::incarnation_key`], which keys [`PRESERVED_UNKNOWN_FIELDS`], so each
/// 2 s dashboard pass inserted a fresh entry that no later rewrite could ever
/// remove — an unbounded table on a record that never changes. The mtime is
/// stable across parses and is a truthful age for the file. `now` only when the
/// file cannot be stamped at all.
fn record_created(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(now_secs, |since| since.as_secs())
}

/// Record files whose status this process already reported as unreadable, so a
/// 2 s refresh does not log the same line forever.
static UNKNOWN_STATUS_WARNED: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn warn_unknown_status_once(path: &Path, status: &str) {
    let key = format!("{}|{status}", path.display());
    let first = {
        let mut warned = UNKNOWN_STATUS_WARNED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        warned.insert(key)
    };
    if first {
        crate::log::warning(
            "registry",
            &format!(
                "record {} carries status `{}`, which is not in the status vocabulary: no status write can move it (fix the record or delete it with `mx worker kill NAME --forget`)",
                display_safe(&path.display().to_string(), false),
                display_safe(status, false)
            ),
        );
    }
}

fn read_worker_text(text: &str, path: &Path) -> Result<Worker, String> {
    use super::record::intern;
    let mut scan = Scan::new(text.as_bytes());
    scan.ws();
    scan.expect(b'{')?;
    let mut name = None;
    let mut harness = None;
    let mut task = None;
    let mut dir = None;
    let mut session = None;
    let mut incarnation = None;
    let mut created = None;
    let mut updated = None;
    let mut status = None;
    let mut orchestrator = None;
    let mut parent = None;
    let mut depth = None;
    let mut socket = None;
    let mut objective = None;
    let mut model = None;
    // Schema version: absent means a legacy v0 record, which is tolerated
    // and upgraded to version 1 on rewrite. The value is not kept: this
    // build only ever writes version 1, and a higher version's unknown
    // fields are preserved raw instead (see `PRESERVED_UNKNOWN_FIELDS`).
    let mut version_seen = false;
    // Unknown pairs (RG-01), first occurrence wins like every other key.
    // The set only allocates once a first unknown key is captured, and it
    // keeps the duplicate check linear on a record full of unknown keys.
    let mut unknown: Vec<(String, Json)> = Vec::new();
    let mut unknown_seen: HashSet<String> = HashSet::new();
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
            // Absent on every record written before the token existed:
            // the legacy identity in `same_incarnation` covers it, and the
            // record is never refused for lacking the field.
            "incarnation" if incarnation.is_none() => {
                incarnation = Some(scan.string()?);
            }
            "created" if created.is_none() => created = scan.u64()?,
            "updated" if updated.is_none() => updated = scan.u64()?,
            "status" if status.is_none() => status = Some(scan.string()?),
            "orchestrator" if orchestrator.is_none() => orchestrator = Some(scan.string()?),
            "parent" if parent.is_none() => parent = Some(scan.string()?),
            "depth" if depth.is_none() => depth = scan.u64()?,
            "socket" if socket.is_none() => socket = Some(scan.string()?),
            "objective" if objective.is_none() => objective = Some(scan.string()?),
            "model" if model.is_none() => model = Some(scan.string()?),
            "version" if !version_seen => {
                version_seen = true;
                // Tolerate any version value (number, string, ...): the
                // version never refuses the record by itself. Its
                // *presence* still marks the record as non-legacy for the
                // identity-field requirement below (RG-05).
                let _ = scan.u64()?;
            }
            _ => {
                if KNOWN_RECORD_KEYS.contains(&key.as_str())
                    || unknown_seen.contains(&key)
                {
                    // A duplicated known key, or a repeated unknown one:
                    // the first occurrence already won, discard this one.
                    scan.skip_value(0)?;
                } else {
                    // RG-01: keep the raw pair so a rewrite by this build
                    // re-emits it instead of silently dropping a field a
                    // newer mx wrote (possibly a restrictive one).
                    let value = scan.value_json(0)?;
                    unknown_seen.insert(key.clone());
                    unknown.push((key, value));
                }
            }
        }
    }
    scan.ws();
    if scan.pos != scan.b.len() {
        return Err(format!("unexpected trailing input at char {}", scan.pos));
    }
    let name = name.ok_or("missing name")?;
    let session = session.ok_or("missing session")?;
    // RG-05: `created`/`updated`/`harness`/`status` are identity-bearing
    // fields a current writer always emits, so their absence means the
    // record was truncated or hand-corrupted — and the defaults below
    // would mask it (a defaulted `created` of "now" never matches
    // `update()`'s identity check, silently orphaning the worker). A
    // record carrying a `version` key (every writer since RG-01) is
    // therefore *required* to carry them all. A version-less legacy
    // record keeps the historical defaults, but the defaulting is now
    // warned about instead of silent. Presence is the `Option` check:
    // a present-but-wrong-typed numeric field reads as missing, exactly
    // as before, and now refuses (or warns) instead of falling back
    // invisibly.
    let mut missing_identity: Vec<&str> = Vec::new();
    if created.is_none() {
        missing_identity.push("created");
    }
    if updated.is_none() {
        missing_identity.push("updated");
    }
    if harness.is_none() {
        missing_identity.push("harness");
    }
    if status.is_none() {
        missing_identity.push("status");
    }
    if !missing_identity.is_empty() {
        if version_seen {
            return Err(format!("missing {}", missing_identity[0]));
        }
        crate::log::warning(
            "registry",
            &format!(
                "record {} is a legacy version-less record missing identity field(s) {}: defaults applied instead of refusing the record",
                display_safe(&path.display().to_string(), false),
                missing_identity.join(",")
            ),
        );
    }
    let created = created.unwrap_or_else(|| record_created(path));
    // A status outside the vocabulary is read verbatim and never invented away
    // (SPEC-01 §1: `mx worker list --json` reports what the record says). Every
    // row of `can_transition` treats an unknown `from` as immovable, so such a
    // record is only *moved* by fixing it on disk or deleting it with
    // `--forget`; the refusal message names the corrupt value so the operator
    // sees the cause instead of a transition they cannot explain
    // (`worker::kill::kill_refusal`).
    let status = status.unwrap_or_else(|| "waiting".to_string());
    if !KNOWN_STATUSES.contains(&status.as_str()) {
        warn_unknown_status_once(path, &status);
    }
    let worker = Worker {
        name: name.into(),
        harness: intern(&harness.unwrap_or_else(|| "claude".to_string())),
        task: task.unwrap_or_default().into(),
        dir: PathBuf::from(dir.unwrap_or_else(|| ".".to_string())).into(),
        session: session.into(),
        incarnation: incarnation.unwrap_or_default().into(),
        created,
        updated: updated.unwrap_or(created),
        status: intern(&status),
        orchestrator: orchestrator.unwrap_or_default().into(),
        parent: parent.unwrap_or_default().into(),
        depth: depth.unwrap_or(0) as usize,
        socket: intern(&socket.unwrap_or_default()),
        objective: objective.unwrap_or_default().into(),
        model: intern(&model.unwrap_or_default()),
        // Not in the record: a parsed worker has not been judged yet.
        health: crate::registry::Health::Unknown,
        last_output_secs: None,
        turn_failures: 0,
        turn_retry_at: None,
        idle: false,
    };
    remember_unknown_fields(&worker, unknown);
    Ok(worker)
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

    /// Materialise one value as a raw [`Json`], with exactly the validation
    /// `skip_value` applies (escapes, numbers, literals, the depth cap), so
    /// capturing an unknown field cannot accept bytes the skipping path
    /// would have rejected. Only unknown record fields take this path.
    fn value_json(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 64 {
            return Err("JSON nesting too deep".to_string());
        }
        self.ws();
        match self.peek() {
            None => Err("unexpected end of input".to_string()),
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b'{') => {
                self.pos += 1;
                self.ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(Json::Object(Vec::new()));
                }
                let mut items = Vec::new();
                loop {
                    self.ws();
                    let key = self.string()?;
                    self.ws();
                    self.expect(b':')?;
                    let value = self.value_json(depth + 1)?;
                    items.push((key, value));
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(Json::Object(items));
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
                    return Ok(Json::Array(Vec::new()));
                }
                let mut items = Vec::new();
                loop {
                    items.push(self.value_json(depth + 1)?);
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return Err("expected `,` or `]` in array".to_string()),
                    }
                }
            }
            Some(b't') => {
                self.literal(b"true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal(b"false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal(b"null")?;
                Ok(Json::Null)
            }
            Some(byte) if byte == b'-' || byte.is_ascii_digit() => {
                Ok(Json::Number(scan_number(self.b, &mut self.pos)?.to_string()))
            }
            Some(byte) => Err(format!(
                "unexpected `{}` at char {}",
                char::from(byte),
                self.pos
            )),
        }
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
                scan_number(self.b, &mut self.pos).map(|_| ())
            }
            Some(byte) => Err(format!(
                "unexpected `{}` at char {}",
                char::from(byte),
                self.pos
            )),
        }
    }
}
