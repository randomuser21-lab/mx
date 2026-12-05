use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Hand freed heap pages back to the kernel.
///
/// The dashboard's refresh thread parses megabytes of registry JSON and drops
/// it every couple of seconds. glibc keeps those pages in its per-thread
/// arenas, so without this the resident set tracks the registry size instead of
/// staying flat. `malloc_trim` only releases memory that is already free and
/// takes no pointers, so it cannot disturb live allocations.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn release_free_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: no pointers cross this boundary; the call only returns free
    // arenas to the kernel.
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn release_free_memory() {}

/// Cap glibc's per-thread malloc arenas at one before any worker thread
/// starts.
///
/// Each arena reserves address space and keeps its own free pages, so a
/// two-thread dashboard pays for a second arena whose only purpose is to hold
/// the refresh thread's parse scratch. One arena keeps the resident set at the
/// single-threaded figure. Must run before the first extra thread allocates;
/// calling it later changes nothing.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn limit_malloc_arenas() {
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    // M_ARENA_MAX from glibc's malloc.h.
    const M_ARENA_MAX: i32 = -8;
    // SAFETY: `mallopt` only adjusts allocator tuning; no pointers cross.
    unsafe {
        mallopt(M_ARENA_MAX, 1);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn limit_malloc_arenas() {}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parse an RFC 3339 timestamp into whole seconds since the Unix epoch. The
/// time is optional: a bare `YYYY-MM-DD` is midnight UTC, so the same parser
/// serves both the Prime roster (`2026-11-12T20:58:32.810Z`) and the
/// `--before` value a human types (`2026-11-22`).
///
/// A hand-rolled parser because mx has no date dependency. The year is bounded
/// to 1970..=9999: a report's `ts` is seconds since the epoch, so nothing older
/// exists to match, and the bound keeps a 19-digit typo out of the civil-date
/// math, where it would overflow instead of parsing.
pub fn parse_rfc3339_secs(text: &str) -> Option<u64> {
    let text = text.trim();
    let (date, time) = match text.split_once('T') {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
    {
        return None;
    }
    let (hour, minute, second, offset) = match time {
        Some(time) => parse_time(time)?,
        None => (0, 0, 0, 0),
    };
    let seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    u64::try_from(seconds).ok()
}

/// `HH:MM[:SS][.fraction][Z|±HH:MM]`, as `(hour, minute, second, seconds east
/// of UTC)`. A stamp with no offset at all is read as UTC, the way a user
/// typing `2026-11-22T17:16:26` means it.
fn parse_time(text: &str) -> Option<(i64, i64, i64, i64)> {
    // Order matters: RFC 3339 puts the fraction *before* the offset
    // (`20:58:32.810-05:00`), so the offset has to be split off first.
    // Stripping the fraction first silently discarded a negative offset.
    let (body, offset) = match text.find(['+', '-']) {
        Some(pos) => {
            let sign = if text.as_bytes()[pos] == b'+' { 1 } else { -1 };
            (&text[..pos], sign * parse_offset(&text[pos + 1..])?)
        }
        None => (text.strip_suffix('Z').unwrap_or(text), 0),
    };
    // The fraction is not seconds: sub-second precision cannot change which
    // whole second a report falls in, and `ts` is whole seconds.
    let mut parts = body.split('.').next()?.split(':');
    let hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next()?.parse().ok()?;
    let second: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some((hour, minute, second, offset))
}

/// Seconds east of UTC for an RFC 3339 offset body: `02:00`, `0200` or `02`.
/// The shape is validated instead of collecting digits from anywhere in the
/// string, so `+aa11` and `+02:00junk` are refused rather than guessed.
fn parse_offset(body: &str) -> Option<i64> {
    if body.is_empty() || !body.is_ascii() {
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

/// Howard Hinnant's civil-date conversion, with 1970-01-01 as day zero.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Build identity for `mx --version` and the MCP `serverInfo`. The build
/// script derives `MX_VERSION` from the checkout (Cargo version plus the
/// commit count and short hash), so the number changes with every commit;
/// a build without git falls back to the Cargo version alone.
pub fn version() -> &'static str {
    option_env!("MX_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// `(major, minor, patch)` parsed out of a version string, a missing component
/// counting as 0. Each dot-separated component is read by its leading number,
/// so build suffixes (`0.1.0+218.742a5076`) and letter tags (`3.3a`) parse.
/// The first whitespace token that yields a major number wins, which lets a
/// prefixed line such as `tmux 3.8` parse the same as a bare `3.8`.
/// `None` when no component carries a leading number.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    for token in s.split_whitespace() {
        let mut parts = token.split('.');
        let major = match parts.next().and_then(head_number) {
            Some(n) => n,
            None => continue,
        };
        let minor = parts.next().and_then(head_number).unwrap_or(0);
        let patch = parts.next().and_then(head_number).unwrap_or(0);
        return Some((major, minor, patch));
    }
    None
}

/// The leading number of `s`, or `None` when it does not start with one.
fn head_number(s: &str) -> Option<u32> {
    let end = s
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    s[..end].parse().ok()
}

pub fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn config_dir() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("multiplexeur")
}

pub fn global_config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Where the global (cross-project) state lives.
///
/// `MX_STATE_HOME` overrides the root (tests and the rare user who wants the
/// store elsewhere); otherwise it is `~/.mx`. This is deliberately a
/// *global* location: a project's workers, transcripts and status survive the
/// deletion of the project folder, because they never lived inside it.
pub fn state_home() -> PathBuf {
    env::var_os("MX_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            // Unit tests exercise error paths that mirror to the global history;
            // keep them off the real `~/.mx`.
            if cfg!(test) {
                Some(env::temp_dir().join("mx-test-state"))
            } else {
                home_dir().map(|h| h.join(".mx"))
            }
        })
        .unwrap_or_else(|| PathBuf::from(".mx"))
}

/// A stable, filesystem-safe key for a project root.
///
/// The hash is over the *canonical* path, so deleting and recreating the
/// project at the same location keeps the same key (and therefore the same
/// workers). The human slug in front only makes the directory browsable.
fn project_key(root: &Path) -> String {
    let abs = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let name = abs
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let hash = fnv1a(&abs.to_string_lossy());
    let slug = slugify(&name);
    if slug == "worker" {
        format!("{:016x}", hash)
    } else {
        format!("{}-{:016x}", slug, hash)
    }
}

/// The per-project state directory, global unless `MX_STATE_MODE=local`.
///
/// In local mode the store is `root/.mx` (the historical layout, kept
/// for the test suite and for anyone who wants the data to live with the
/// project). The default is global: `state_home()/projects/<key>`.
pub fn project_state_dir(root: &Path) -> PathBuf {
    let local = match env::var_os("MX_STATE_MODE") {
        Some(v) => v.to_string_lossy() == "local",
        // Unit tests compile this crate with `cfg(test)` and call this directly
        // with temp roots: keep them on the historical local layout so they
        // never touch the real `~/.mx`. The shipped binary (and the
        // integration tests that run it) default to the global store.
        None => cfg!(test),
    };
    if local {
        return root.join(".mx");
    }
    project_store_dir(root)
}

/// The global per-project store directory (`state_home()/projects/<key>`),
/// regardless of `MX_STATE_MODE`. `master` reads this store directly, so it
/// must recover a project root by comparing against it, not against the
/// local `root/.mx` that `project_state_dir` returns in local mode.
pub fn project_store_dir(root: &Path) -> PathBuf {
    state_home().join("projects").join(project_key(root))
}

pub fn project_config_path(root: &Path) -> PathBuf {
    project_state_dir(root).join("config.toml")
}

pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_dash = false;
    for ch in input.chars() {
        let folded = fold_latin(ch);
        if folded.is_ascii_alphanumeric() {
            out.push(folded.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "worker".to_string()
    } else {
        out
    }
}

/// Fold the accented letters people commonly use in project and agent names.
/// Session names and file names stay ASCII, which keeps tmux targets simple.
fn fold_latin(ch: char) -> char {
    match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => 'a',
        'ç' | 'Ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => 'o',
        'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' | 'Ÿ' => 'y',
        'œ' | 'Œ' => 'o',
        'æ' | 'Æ' => 'a',
        other => other,
    }
}

pub fn truncate_slug(input: &str, max: usize) -> String {
    let s = slugify(input);
    if s.chars().count() <= max {
        s
    } else {
        s.chars()
            .take(max)
            .collect::<String>()
            .trim_end_matches('-')
            .to_string()
    }
}

pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '-' | '.' | '/' | ':' | '@' | '%' | '+' | ',' | '=')
    });
    if safe {
        s.to_string()
    } else {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('\'');
        for ch in s.chars() {
            if ch == '\'' {
                out.push_str("'\\''");
            } else {
                out.push(ch);
            }
        }
        out.push('\'');
        out
    }
}

pub fn random_id() -> String {
    use std::sync::{Mutex, OnceLock};
    // One buffered `/dev/urandom` handle per process instead of opening the
    // device on every `atomic_write`. A poisoned lock or an unavailable device
    // falls back to the time/pid mix, exactly as a failed open used to.
    static URANDOM: OnceLock<Mutex<Option<fs::File>>> = OnceLock::new();
    let mut bytes = [0u8; 4];
    let ok = URANDOM
        .get_or_init(|| Mutex::new(fs::File::open("/dev/urandom").ok()))
        .lock()
        .map(|mut guard| match guard.as_mut() {
            Some(f) => f.read_exact(&mut bytes).is_ok(),
            None => false,
        })
        .unwrap_or(false);
    let n = if ok {
        u32::from_le_bytes(bytes)
    } else {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        // Mix a per-call counter so two threads in the same second cannot collide.
        let c = COUNTER.fetch_add(1, Ordering::Relaxed);
        let t = now_secs() as u32;
        t ^ (std::process::id() << 8) ^ c.rotate_left(16) ^ 0x9e37_79b9
    };
    format!("{:06x}", n & 0x00ff_ffff)
}

/// Remove ANSI escapes and control characters from a captured terminal pane,
/// keeping newlines.
///
/// This is an alias for [`display_safe`] with `keep_newlines = true`: both
/// route through the same [`sanitize_into`] walk, so they cannot drift. The
/// name exists for call sites that read as "sanitize this capture" and to
/// preserve the line structure of multi-line terminal output (the preview
/// joins captured lines before drawing). Use [`display_safe`] directly when
/// you need the flattened, single-line form (`keep_newlines = false`).
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    sanitize_into(&mut out, input, false);
    out
}

/// Skip the body of an escape sequence whose leading `ESC` the caller already
/// consumed. CSI (`ESC [`) runs to a final byte in `@..=~`; OSC (`ESC ]`) and
/// DCS/SOS/PM/APC (`ESC P/^/_/X`) run to BEL or ST (`ESC \`). This is the one
/// copy of the skip state machine: both [`sanitize_into`] and
/// [`SanitizedChars`] route through it, so the buffered and streaming
/// sanitizers cannot drift apart and leak an injection.
fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
        Some(']' | 'P' | '^' | '_' | 'X') => skip_string(chars),
        _ => {}
    }
}

/// Skip an OSC/DCS/SOS/PM/APC string body up to BEL or ST (`ESC \`).
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        if c == '\x07' {
            break;
        }
        if c == '\x1b' && chars.peek() == Some(&'\\') {
            chars.next();
            break;
        }
    }
}

/// Shared walk behind the sanitizer and [`display_safe`]. `flatten_newlines`
/// turns `\n` into a space; the sanitizer only ever emits `\n` as its sole
/// surviving control character, so folding it here is equivalent to a second
/// pass over the cleaned text.
fn sanitize_into(out: &mut String, input: &str, flatten_newlines: bool) {
    // Fast path: when the input is pure printable ASCII (every byte >= 0x20,
    // not DEL) there is no escape, control, tab or newline to rewrite, so the
    // sanitized form is the input verbatim. This is the common case for worker
    // names, tasks and paths, and skips the char walk. The `is_ascii` guard is
    // load-bearing: a non-ASCII char (e.g. the 8-bit CSI U+009B, bytes
    // 0xC2 0x9B) has bytes >= 0x20 but is a C1 control the walk must strip, so
    // anything non-ASCII has to take the slow path.
    if input.is_ascii() && input.bytes().all(|c| c >= 0x20 && c != 0x7f) {
        out.push_str(input);
        return;
    }
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => skip_escape(&mut chars),
            '\n' if flatten_newlines => out.push(' '),
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\r' => {}
            // C1 controls (U+0080..U+009F) include the 8-bit CSI and are just
            // as dangerous as their ESC equivalents.
            c if !c.is_control() => out.push(c),
            _ => {}
        }
    }
}

/// Make any external string safe to place in the frame: strip ANSI/OSC and
/// control characters, expand tabs, and optionally flatten newlines.
///
/// Worker names, tasks and paths come from state files and config, so they
/// must be treated as untrusted display data.
pub fn display_safe(input: &str, keep_newlines: bool) -> String {
    let mut out = String::with_capacity(input.len());
    display_safe_into(&mut out, input, keep_newlines);
    out
}

/// Append the [`display_safe`] form of `input` to `out`.
pub fn display_safe_into(out: &mut String, input: &str, keep_newlines: bool) {
    sanitize_into(out, input, !keep_newlines);
}

pub fn char_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp == 0 || ch.is_control() {
        return 0;
    }
    // ASCII and Latin-1 printable: one column, and the common case by far.
    // Every zero-width and wide range below starts at 0x300 or higher, so this
    // skips ~45 range comparisons per character on the per-frame path.
    if cp < 0x300 {
        return 1;
    }
    // Common combining marks and zero-width characters.
    if (0x0300..=0x036f).contains(&cp)
        || (0xfe00..=0xfe0f).contains(&cp)
        || cp == 0x200b
        || cp == 0x200c
        || cp == 0x200d
        || cp == 0xfeff
    {
        return 0;
    }
    // East Asian wide/fullwidth ranges, enough for terminal layout.
    // Emoji presentation and pictographs. Several blocks outside the
    // 1F300-1F64F range are 2 columns wide in most terminals.
    if cp == 0x2b50
        || cp == 0x2b55
        || cp == 0x231a
        || cp == 0x231b
        || (0x23e9..=0x23ec).contains(&cp)
        || cp == 0x23f0
        || cp == 0x23f3
        || (0x25fd..=0x25fe).contains(&cp)
        || (0x2614..=0x2615).contains(&cp)
        || (0x2648..=0x2653).contains(&cp)
        || cp == 0x267f
        || cp == 0x2693
        || cp == 0x26a1
        || (0x26aa..=0x26ab).contains(&cp)
        || (0x26bd..=0x26be).contains(&cp)
        || (0x26c4..=0x26c5).contains(&cp)
        || cp == 0x26ce
        || cp == 0x26d4
        || cp == 0x26ea
        || (0x26f2..=0x26f3).contains(&cp)
        || cp == 0x26f5
        || cp == 0x26fa
        || cp == 0x26fd
        || cp == 0x2705
        || (0x270a..=0x270b).contains(&cp)
        || cp == 0x2728
        || cp == 0x274c
        || cp == 0x274e
        || (0x2753..=0x2755).contains(&cp)
        || cp == 0x2757
        || (0x2795..=0x2797).contains(&cp)
        || cp == 0x27b0
        || cp == 0x27bf
        || (0x1100..=0x115f).contains(&cp)
        || (0x2e80..=0xa4cf).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe30..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x1f300..=0x1f64f).contains(&cp)
        || (0x1f680..=0x1f6ff).contains(&cp)
        || (0x1f700..=0x1f77f).contains(&cp)
        || (0x1f780..=0x1f7ff).contains(&cp)
        || (0x1f800..=0x1f8ff).contains(&cp)
        || (0x1f900..=0x1f9ff).contains(&cp)
        || (0x1fa70..=0x1faff).contains(&cp)
        || (0x20000..=0x3fffd).contains(&cp)
    {
        2
    } else {
        1
    }
}

pub fn display_width(s: &str) -> usize {
    let mut walk = ClusterWalk::new(s.chars());
    let mut width = 0;
    while let Some(w) = walk_cluster(&mut walk, |_| {}) {
        width += w;
    }
    width
}

/// Lookahead a cluster walk may need per step: the current character plus the
/// one after it, which the ZWJ rule inspects before folding a join into the
/// running cluster. Regional-indicator pairs and ZWJ continuations both need
/// at most this many characters buffered at once.
const CLUSTER_LOOKAHEAD: usize = 2;

/// Streams `char`s and exposes a two-character peek/take window, so a cluster
/// can be recognised one character at a time without collecting the whole
/// string. Replaces the `Vec<char>` the measuring helpers used to build.
struct ClusterWalk<I: Iterator<Item = char>> {
    src: I,
    buf: [char; CLUSTER_LOOKAHEAD],
    len: usize,
}

impl<I: Iterator<Item = char>> ClusterWalk<I> {
    fn new(src: I) -> Self {
        ClusterWalk {
            src,
            buf: ['\0'; CLUSTER_LOOKAHEAD],
            len: 0,
        }
    }

    /// Refill the window from the source, up to [`CLUSTER_LOOKAHEAD`] chars.
    fn fill(&mut self) {
        while self.len < CLUSTER_LOOKAHEAD {
            match self.src.next() {
                Some(c) => {
                    self.buf[self.len] = c;
                    self.len += 1;
                }
                None => break,
            }
        }
    }

    /// The character `offset` places ahead without consuming it.
    fn peek(&mut self, offset: usize) -> Option<char> {
        self.fill();
        self.buf.get(offset).copied().filter(|_| offset < self.len)
    }

    /// The next character, consuming it.
    fn take(&mut self) -> Option<char> {
        self.fill();
        if self.len == 0 {
            return None;
        }
        let c = self.buf[0];
        self.buf.copy_within(1..self.len, 0);
        self.len -= 1;
        Some(c)
    }
}

/// Walk the next rendered cluster, handing each of its characters to `emit` as
/// it is consumed, and return the cluster's width in columns (or `None` at end
/// of input).
///
/// The caller can decide to reject the cluster after the fact — for example
/// when it overruns a column budget — by truncating whatever `emit` appended.
/// Consuming as we go keeps the walk a single pass with no per-cluster buffer.
fn walk_cluster<I: Iterator<Item = char>>(
    walk: &mut ClusterWalk<I>,
    mut emit: impl FnMut(char),
) -> Option<usize> {
    let base = walk.take()?;
    emit(base);
    let cp = base as u32;
    // Regional indicators pair into one flag glyph (2 columns total).
    if (0x1f1e6..=0x1f1ff).contains(&cp) {
        if let Some(second) = walk.peek(0) {
            if (0x1f1e6..=0x1f1ff).contains(&(second as u32)) {
                walk.take();
                emit(second);
            }
        }
        return Some(2);
    }
    let mut w = char_width(base);
    let mut joined = false;
    while let Some(next) = walk.peek(0) {
        let n = next as u32;
        if n == 0xfe0f {
            if w == 1 {
                w = 2;
            }
        } else if n == 0xfe0e || (0x1f3fb..=0x1f3ff).contains(&n) {
            // Zero-width variation selector or a skin-tone modifier: part of
            // the cluster, but no extra columns.
        } else if n == 0x200d {
            // A ZWJ joins the next glyph, so both count once. When the
            // character after the ZWJ is a space or a control code - which is
            // exactly what padding appends - swallowing it would report a
            // column the terminal never draws, and `pad_right` overflowed its
            // budget by one cell.
            match walk.peek(1) {
                Some(after) if !after.is_whitespace() && !after.is_control() => {
                    walk.take();
                    emit(next);
                    let joined_char = walk.take().expect("peeked above");
                    emit(joined_char);
                    joined = true;
                    continue;
                }
                _ => break,
            }
        } else {
            break;
        }
        walk.take();
        emit(next);
    }
    if joined {
        w = w.max(2);
    }
    Some(w)
}

/// Byte length of the first rendered cluster of `s`, or 0 when it is empty.
pub fn cluster_len(s: &str) -> usize {
    let mut walk = ClusterWalk::new(s.chars());
    let mut len = 0;
    let _ = walk_cluster(&mut walk, |c| len += c.len_utf8());
    len
}

/// Byte index of the largest prefix of `s` that fits `max_width` display
/// columns, cut at a rendered-cluster boundary.
///
/// Wrapping long tokens with this instead of per-character `char_width`
/// arithmetic keeps a variation selector (`❤️`), a ZWJ join (`👨‍👩`) or a
/// regional-indicator pair together: splitting one across two rows renders
/// columns the sum of the code points does not predict.
pub fn boundary_at(s: &str, max_width: usize) -> usize {
    let mut walk = ClusterWalk::new(s.chars());
    let mut used = 0;
    let mut len = 0;
    loop {
        let start = len;
        // The cluster's bytes are appended as the walk consumes them, so an
        // overrunning cluster is dropped by rewinding to where it began.
        match walk_cluster(&mut walk, |c| len += c.len_utf8()) {
            Some(w) if used + w <= max_width => used += w,
            _ => return start,
        }
    }
}

/// Largest prefix of `s` that fits `max_width` display columns.
///
/// **Precondition:** `s` must already be sanitized for terminal output. This
/// function only *measures* clusters and cuts on a cluster boundary; it does
/// not strip control characters, CSI/OSC/DCS escapes or tabs. A raw record
/// field passed straight in would leak those bytes into the terminal. Callers
/// must sanitize first (e.g. [`display_safe`] / [`sanitize_terminal_text`], or
/// the `SanitizedChars` walk used by [`push_display`]); the current callers
/// do, which is the only reason this is safe. A future caller with raw text
/// must sanitize before calling, or use [`push_display`] which sanitizes and
/// clips in one pass.
pub fn clip(s: &str, max_width: usize) -> String {
    let mut out = String::with_capacity(s.len());
    clip_into(&mut out, s, max_width);
    out
}

/// Append the largest prefix of `s` that fits `max_width` columns to `out`,
/// returning the number of columns appended. The destination is reused rather
/// than allocated, and the walk matches [`display_width`] cluster for cluster
/// so the result is never wider than the budget.
pub fn clip_into(out: &mut String, s: &str, max_width: usize) -> usize {
    let mut walk = ClusterWalk::new(s.chars());
    let mut used = 0;
    // Mark where each cluster begins so a cluster that would overrun the
    // budget can be undone by truncating just its characters.
    let mut start = out.len();
    while let Some(w) = walk_cluster(&mut walk, |c| out.push(c)) {
        if used + w > max_width {
            out.truncate(start);
            break;
        }
        used += w;
        start = out.len();
    }
    used
}

/// Sanitize `input` (strip CSI/OSC/DCS and control characters, expand a tab to
/// four spaces, flatten `\n` to a space) and append the largest prefix that
/// fits `max_width` display columns to `out`. Returns the columns actually
/// appended. One cluster walk, no intermediate allocation.
pub fn push_display(out: &mut String, input: &str, max_width: usize) -> usize {
    let mut walk = ClusterWalk::new(SanitizedChars::new(input));
    let mut used = 0;
    // As with `clip_into`, a cluster that overruns the budget is undone by
    // truncating back to the last accepted boundary.
    let mut start = out.len();
    while let Some(w) = walk_cluster(&mut walk, |c| out.push(c)) {
        if used + w > max_width {
            out.truncate(start);
            break;
        }
        used += w;
        start = out.len();
    }
    used
}

/// Streams the [`display_safe`]-equivalent form of an input without an
/// intermediate allocation: escape sequences are skipped, `\t` expands to four
/// spaces and `\n` becomes a space, with all other control characters dropped.
///
/// Pairing this iterator with [`ClusterWalk`] gives `push_display` exactly the
/// character stream `display_safe` would have produced, so its clusters — and
/// therefore its column counts — match [`clip`] on the sanitized text.
struct SanitizedChars<'a> {
    src: std::iter::Peekable<std::str::Chars<'a>>,
    /// Spaces still owed by a tab expansion.
    ready_len: usize,
}

impl<'a> SanitizedChars<'a> {
    fn new(input: &'a str) -> Self {
        SanitizedChars {
            src: input.chars().peekable(),
            ready_len: 0,
        }
    }
}

impl Iterator for SanitizedChars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        if self.ready_len > 0 {
            self.ready_len -= 1;
            return Some(' ');
        }
        while let Some(ch) = self.src.next() {
            match ch {
                '\x1b' => skip_escape(&mut self.src),
                '\n' => return Some(' '),
                '\t' => {
                    self.ready_len = 3;
                    return Some(' ');
                }
                '\r' => {}
                c if !c.is_control() => return Some(c),
                _ => {}
            }
        }
        None
    }
}

pub fn human_age(created: u64) -> String {
    let now = now_secs();
    let age = now.saturating_sub(created);
    if age < 60 {
        format!("{}s", age)
    } else if age < 3600 {
        format!("{}m", age / 60)
    } else if age < 86_400 {
        format!("{}h", age / 3600)
    } else {
        format!("{}d", age / 86_400)
    }
}

pub fn shorten_path(path: &str, max: usize) -> String {
    if display_width(path) <= max || max < 8 {
        return clip(path, max);
    }
    // Find the byte offset of the longest suffix that fits the tail budget (the
    // three dots reserve `max - 3` columns) with one forward sliding window
    // over the same `char_width`s the old reverse walk used, so the cut is
    // identical. `start` is always a char boundary.
    let budget = max.saturating_sub(3);
    let mut start = 0usize;
    let mut tail = 0usize;
    for ch in path.chars() {
        tail += char_width(ch);
        while tail > budget {
            let head = path[start..].chars().next().expect("start is a boundary");
            tail -= char_width(head);
            start += head.len_utf8();
        }
    }
    // Hard-clip the final string in place: a variation selector can make the
    // last cluster wider than the sum of its `char_width`s, so the budget above
    // is not by itself the guarantee. `boundary_at` gives the cut length and
    // `truncate` reuses the one allocation instead of the old measure-then-clip
    // that built a second string.
    let mut out = String::with_capacity(3 + (path.len() - start));
    out.push_str("...");
    out.push_str(&path[start..]);
    let keep = boundary_at(&out, max);
    out.truncate(keep);
    out
}

pub fn which(command: &str) -> Option<PathBuf> {
    if command.contains('/') {
        let p = PathBuf::from(command);
        return if is_executable(&p) { Some(p) } else { None };
    }
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        let candidate = dir.join(command);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn first_token(command: &str) -> String {
    command
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == '\'' || c == '"')
        .to_string()
}

pub fn ensure_dir(path: &Path) -> std::io::Result<()> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        // `create_dir_all` would fail here too, but the callers treat any
        // Ok as proof of a usable directory. An existing regular file must
        // not pretend to be one.
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "{} exists and is not a directory",
                display_safe(&path.display().to_string(), false)
            ),
        )),
        Err(_) => fs::create_dir_all(path),
    }
}

pub fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    atomic_write_durable(path, content, true)
}

/// Write `content` to `path` atomically. When `durable` is true the temp file
/// and the parent directory are `sync_all`ed so a crash leaves either the old
/// or the new state; callers that only need atomicity (not crash durability)
/// pass `false` and skip the two fsyncs.
pub fn atomic_write_durable(path: &Path, content: &str, durable: bool) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // A unique temp name keeps concurrent mx processes from writing the same
    // file. sync_all means a crash leaves either the old or the new state.
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), random_id()));
    let mode = fs::metadata(path).ok().map(|m| m.permissions());
    let result = (|| -> std::io::Result<()> {
        // Create the temp with the target's mode up front, so the common case
        // needs no follow-up `set_permissions` (the umask can still clear bits,
        // handled below only when the result actually differs).
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        if let Some(mode) = &mode {
            opts.mode(mode.mode());
        }
        let mut file = opts.open(&tmp)?;
        if let Some(mode) = &mode {
            // A 0600 file (provider keys live in some of these) must not widen
            // to 0644 just because mx rewrote it. Only correct the mode when the
            // created file (after umask) actually differs from the target's.
            let created = fs::metadata(&tmp).map(|m| m.permissions().mode()).unwrap_or(0);
            if created & 0o7777 != mode.mode() & 0o7777 {
                fs::set_permissions(&tmp, mode.clone())?;
            }
        }
        file.write_all(content.as_bytes())?;
        if durable {
            file.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    if durable {
        if let Some(parent) = path.parent() {
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}

pub fn fnv1a(s: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// `XDG_RUNTIME_DIR` (usually `/run/user/<uid>`), for the `{runtime}` placeholder.
/// Empty when the session did not set it.
pub fn runtime_dir() -> String {
    std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_default()
}

/// Directory holding the per-user tmux sockets.
pub fn socket_dir() -> Option<PathBuf> {
    // tmux places its per-user sockets under TMPDIR (usually /tmp) in a
    // directory named after the uid.
    let base = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    Some(base.join(format!("tmux-{}", uid())))
}


/// Effective uid, read from /proc so mx needs no libc dependency.
pub fn uid() -> u32 {
    // The uid cannot change for the life of the process, so the status file is
    // parsed once and the result cached.
    static UID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UID.get_or_init(|| {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("Uid:"))
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|value| value.parse().ok())
            })
            .unwrap_or(0)
    })
}

/// A temp directory that removes itself when it is dropped.
///
/// Unit tests run on every `cargo test`, so a test that leaks a directory per
/// run fills `/tmp` with megabytes within a week. The drop guard removes the
/// directory on every exit path, a panicking assertion included — a cleanup
/// call at the end of the test body does not.
#[cfg(test)]
pub struct TempRoot(PathBuf);

#[cfg(test)]
impl TempRoot {
    /// Creates `<tmp>/mx-<prefix>-<pid>-<secs>`, clearing anything left over.
    pub fn new(prefix: &str) -> TempRoot {
        let dir = env::temp_dir().join(format!(
            "mx-{}-{}-{}",
            prefix,
            std::process::id(),
            now_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        TempRoot(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
impl std::ops::Deref for TempRoot {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

#[cfg(test)]
impl AsRef<Path> for TempRoot {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temp_root_removes_itself() {
        let path = {
            let root = TempRoot::new("guard");
            fs::write(root.path().join("file"), "x").unwrap();
            assert!(root.path().is_dir());
            root.path().to_path_buf()
        };
        // Dropped: nothing may be left behind, or every test run grows /tmp.
        assert!(!path.exists(), "{} survived its guard", path.display());
    }

    #[test]
    fn version_is_never_empty() {
        // The composition contract: build.rs can only ever append a suffix
        // to the Cargo version ("0.1.0+13.e9d2e458.dirty"), so the base must
        // always be the prefix, git checkout or not.
        let v = version();
        assert!(
            v.starts_with(env!("CARGO_PKG_VERSION")),
            "{v} does not start with the Cargo version"
        );
        if let Some(suffix) = v.strip_prefix(&format!("{}+", env!("CARGO_PKG_VERSION"))) {
            let mut parts = suffix.split('.');
            let count = parts.next().unwrap_or_default();
            let hash = parts.next().unwrap_or_default();
            let tail = parts.next();
            assert!(
                !count.is_empty() && count.chars().all(|c| c.is_ascii_digit()),
                "{v}"
            );
            assert!(
                hash.len() >= 6 && hash.chars().all(|c| c.is_ascii_hexdigit()),
                "{v}"
            );
            assert!(tail.is_none() || tail == Some("dirty"), "{v}");
            assert!(parts.next().is_none(), "{v}");
        }
    }

    #[test]
    fn slugify_folds_accents_and_falls_back() {
        assert_eq!(slugify("Réviewer Nord"), "reviewer-nord");
        // Non-Latin input has no ASCII form; the fallback is what makes
        // session_slug append its hash suffix.
        assert_eq!(slugify("日本語"), "worker");
    }

    #[test]
    fn ensure_dir_rejects_a_regular_file() {
        let dir = TempRoot::new("ensure");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        fs::write(&file, "x").unwrap();
        assert!(ensure_dir(&file).is_err());
        assert!(ensure_dir(&dir.join("sub/dir")).is_ok());
    }

    #[test]
    fn clip_keeps_clusters_whole() {
        let clipped = clip("👨‍👩", 2);
        assert!(display_width(&clipped) <= 2, "{clipped:?}");
        assert!(!clipped.ends_with('\u{200d}'), "{clipped:?}");
        assert_eq!(clip("abcdef", 3), "abc");
        // Too wide for the budget: nothing is emitted rather than half a glyph.
        assert_eq!(clip("🇫🇷", 1), "");
    }

    /// Worker terminal output is untrusted: a tab would be expanded by the
    /// terminal to the next 8-column stop, a bare `\r` returns the cursor to
    /// column 0 mid-row, `\x0b`/`\x0c` move it a line, and a surviving escape
    /// sequence can do anything. After sanitizing, nothing may move the cursor
    /// off the row it is drawn on.
    #[test]
    fn sanitize_leaves_nothing_that_moves_the_cursor() {
        let hostile = "a\tb\rc\x0bd\x0ce\x1b[2Jf\x1b]0;title\x07g\x1b(Bh";
        let sanitized = sanitize_terminal_text(hostile);
        // `\x1b[2J` is a CSI and vanishes; `\x1b(B` is a two-byte escape
        // whose final byte is consumed, so only the trailing `B` survives.
        assert_eq!(sanitized, "a    bcdefgBh", "unexpected sanitized text");
        for ch in sanitized.chars() {
            assert_ne!(ch, '\t');
            assert_ne!(ch, '\r');
            assert!(
                !ch.is_control(),
                "control {:#x} survived: {sanitized:?}",
                ch as u32
            );
        }
        // A tab is four columns on screen, and the sanitizer expanded it to
        // four spaces, so the measured width is what the terminal renders.
        assert_eq!(display_width(&sanitized), 13);
        // The line-structured form keeps newlines (the preview joins captured
        // lines before drawing) but is otherwise just as inert.
        let multiline = display_safe("a\tb\r\nc", true);
        assert_eq!(multiline, "a    b\nc");
        assert!(multiline.chars().filter(|c| *c == '\n').count() == 1);
        // `push_display` streams the same sanitized form, so the two agree on
        // every hostile input the width tests use.
        for input in TRICKY.iter().chain(std::iter::once(&hostile)) {
            let mut out = String::new();
            push_display(&mut out, input, usize::MAX / 2);
            assert_eq!(out, display_safe(input, false), "push_display({input:?})");
        }
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    /// Trickier inputs than production sees: emoji ZWJ families, flag pairs,
    /// CJK, combining marks, variation selectors, skin tones and mixtures.
    const TRICKY: &[&str] = &[
        "",
        "hello",
        "abcdef",
        "日本語",
        "aあbい",
        "e\u{0301}clair",
        "👨\u{200d}👩\u{200d}👧\u{200d}👦",
        "👨\u{200d}👩",
        "👨\u{200d}",
        "👨\u{200d} ",
        "🇫🇷",
        "🇫🇷🇩🇪🇪🇸",
        "🇫",
        "🇫\u{200d}🇷",
        "a🇫🇷b",
        "✈\u{fe0f}",
        "✈\u{fe0e}",
        "✈",
        "☺\u{fe0f}x",
        "👍\u{1f3fb}",
        "👍🏽!",
        "👩\u{1f3fb}\u{200d}🚀",
        "❤\u{fe0f}\u{200d}🔥",
        "\u{200b}zero\u{200c}width",
        "mixed 日本 👨\u{200d}👩 abc",
        "a\u{0301}\u{fe0f}b",
        "tab\there",
        "line\nbreak",
        "\x1b[31mred\x1b[0m",
        "\x1b]0;title\x07hello",
        "界",
        "🏳\u{fe0f}\u{200d}🌈",
        "👁\u{200d}🗨",
    ];

    /// Slow reference: the original `Vec<char>` cluster walk, kept here so the
    /// incremental streaming walk is checked against the semantics it
    /// replaced. Returns the cluster width and chars consumed at `chars[i]`.
    fn reference_cluster(chars: &[char], i: usize) -> (usize, usize) {
        let cp = chars[i] as u32;
        if (0x1f1e6..=0x1f1ff).contains(&cp) {
            let paired =
                chars.len() > i + 1 && (0x1f1e6..=0x1f1ff).contains(&(chars[i + 1] as u32));
            return (2, if paired { 2 } else { 1 });
        }
        let mut w = char_width(chars[i]);
        let mut j = i + 1;
        let mut joined = false;
        while j < chars.len() {
            let next = chars[j] as u32;
            if next == 0xfe0f {
                if w == 1 {
                    w = 2;
                }
                j += 1;
            } else if next == 0xfe0e || (0x1f3fb..=0x1f3ff).contains(&next) {
                j += 1;
            } else if next == 0x200d && j + 1 < chars.len() {
                let after = chars[j + 1];
                if after.is_whitespace() || after.is_control() {
                    break;
                }
                j += 2;
                joined = true;
            } else {
                break;
            }
        }
        if joined {
            w = w.max(2);
        }
        (w, j - i)
    }

    fn reference_display_width(s: &str) -> usize {
        let chars: Vec<char> = s.chars().collect();
        let mut i = 0;
        let mut width = 0;
        while i < chars.len() {
            let (w, n) = reference_cluster(&chars, i);
            width += w;
            i += n;
        }
        width
    }

    fn reference_clip(s: &str, max_width: usize) -> String {
        let chars: Vec<char> = s.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        let mut used = 0;
        while i < chars.len() {
            let (w, n) = reference_cluster(&chars, i);
            if used + w > max_width {
                break;
            }
            out.extend(&chars[i..i + n]);
            used += w;
            i += n;
        }
        out
    }

    #[test]
    fn incremental_walk_matches_the_reference() {
        for s in TRICKY {
            assert_eq!(
                display_width(s),
                reference_display_width(s),
                "display_width mismatch for {s:?}"
            );
            for budget in 0..=(reference_display_width(s) + 2) {
                let got = clip(s, budget);
                let want = reference_clip(s, budget);
                assert_eq!(got, want, "clip({s:?}, {budget})");
                assert!(
                    display_width(&got) <= budget,
                    "clip({s:?}, {budget}) produced {got:?}"
                );
            }
        }
    }

    #[test]
    fn clip_into_respects_the_budget_and_reports_columns() {
        for s in TRICKY {
            for budget in 0..=(display_width(s) + 2) {
                let mut out = String::from("KEEP");
                let used = clip_into(&mut out, s, budget);
                let appended = &out[4..];
                assert_eq!(
                    used,
                    display_width(appended),
                    "clip_into({s:?}, {budget}) column count"
                );
                assert!(
                    used <= budget,
                    "clip_into({s:?}, {budget}) exceeded the budget"
                );
                assert_eq!(
                    appended,
                    reference_clip(s, budget),
                    "clip_into({s:?}, {budget})"
                );
                assert!(
                    out.starts_with("KEEP"),
                    "clip_into clobbered existing output"
                );
            }
        }
    }

    #[test]
    fn push_display_matches_display_safe_then_clip() {
        assert_eq!(push_display(&mut String::new(), "", 10), 0);
        // The documented escape case.
        let mut s = String::new();
        assert_eq!(push_display(&mut s, "\x1b]0;t\x07hi", 10), 2);
        assert_eq!(s, "hi");
        // Zero budget appends nothing.
        let mut s = String::new();
        assert_eq!(push_display(&mut s, "hello", 0), 0);
        assert!(s.is_empty());

        for input in TRICKY {
            let safe = display_safe(input, false);
            let full = display_width(&safe);
            for budget in 0..=(full + 2) {
                let mut out = String::new();
                let used = push_display(&mut out, input, budget);
                assert_eq!(
                    out,
                    clip(&safe, budget),
                    "push_display({input:?}, {budget})"
                );
                assert_eq!(
                    used,
                    display_width(&out),
                    "push_display({input:?}, {budget}) columns"
                );
                assert!(
                    used <= budget,
                    "push_display({input:?}, {budget}) over budget"
                );
            }
        }
    }

    #[test]
    fn push_display_reuses_one_buffer_within_budget() {
        // A dashboard renders many cells into a single reused line buffer; the
        // appended slice must never exceed the per-cell budget and must match
        // the display_safe + clip pair.
        let mut line = String::new();
        for (idx, input) in TRICKY.iter().cycle().take(TRICKY.len() * 3).enumerate() {
            let budget = 6;
            let before = line.len();
            let start_col = idx % 3;
            // Pad so cells start at different column offsets, as a layout does.
            line.push_str(&" ".repeat(start_col));
            let used = push_display(&mut line, input, budget);
            let cell = &line[before + start_col..];
            assert!(used <= budget, "cell {idx} exceeded budget: {cell:?}");
            assert_eq!(used, display_width(cell), "cell {idx} column count");
            assert_eq!(
                cell,
                clip(&display_safe(input, false), budget),
                "cell {idx}"
            );
            line.push('|');
            if line.len() > 200 {
                line.clear();
            }
        }
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn atomic_write_keeps_an_existing_files_mode() {
        let dir = TempRoot::new("mode");
        let path = dir.join("settings.json");
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write(&path, "{\"x\":1}").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "a private file was widened on rewrite");
    }
}
