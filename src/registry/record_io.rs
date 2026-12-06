use super::record::Worker;
use super::scan::{scan_literal, scan_number, scan_slice, scan_string, scan_string_into};
use crate::util::{display_safe, now_secs};
use std::fs;
use std::path::{Path, PathBuf};

/// Derived file name (without extension) for a worker record. Also used for
/// the inbox cursor file so both share the same name mapping.
pub fn file_stem(name: &str) -> String {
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
pub fn reset_file_stem_derivations() {
    FILE_STEM_DERIVATIONS.with(|c| c.set(0));
}

#[cfg(test)]
pub fn file_stem_derivations() -> u64 {
    FILE_STEM_DERIVATIONS.with(|c| c.get())
}

/// Append the derived file name (without extension) for `name` to `out`,
/// reusing one buffer across many names instead of allocating a `String` each
/// time. The bytes match [`file_stem`] exactly: the slug, a dash, then the
/// full 64-bit FNV hash as 16 zero-padded lowercase hex digits (32 bits were
/// too easy to collide on for long names).
pub fn file_stem_into(name: &str, out: &mut String) {
    #[cfg(test)]
    FILE_STEM_DERIVATIONS.with(|c| c.set(c.get() + 1));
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
/// [`list`](super::list). The same symlink and size guards as the registry scan apply.
pub fn read_record(path: &Path) -> Result<Worker, String> {
    read_worker(path)
}

pub(crate) fn read_worker(path: &Path) -> Result<Worker, String> {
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
    use super::record::intern;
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
