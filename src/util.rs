use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Build identity for `mx --version` and the MCP `serverInfo`. The build
/// script derives `MX_VERSION` from the checkout (Cargo version plus the
/// commit count and short hash), so the number changes with every commit;
/// a build without git falls back to the Cargo version alone.
pub fn version() -> &'static str {
    option_env!("MX_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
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

pub fn project_state_dir(root: &Path) -> PathBuf {
    root.join(".multiplexeur")
}

pub fn project_config_path(root: &Path) -> PathBuf {
    project_state_dir(root).join("config.toml")
}

pub fn slugify(input: &str) -> String {
    let mut out = String::new();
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
        "agent".to_string()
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
    let mut bytes = [0u8; 4];
    let ok = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    let n = if ok {
        u32::from_le_bytes(bytes)
    } else {
        let t = now_secs() as u32;
        t ^ (std::process::id() << 8) ^ 0x9e37_79b9
    };
    format!("{:06x}", n & 0x00ff_ffff)
}

/// Remove ANSI escapes and control characters from a captured terminal pane.
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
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
                // DCS, SOS, PM and APC strings run until ST (ESC \\) or BEL.
                Some('P' | '^' | '_' | 'X') => {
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
                _ => {}
            },
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\r' => {}
            // C1 controls (U+0080..U+009F) include the 8-bit CSI and are just
            // as dangerous as their ESC equivalents.
            c if !c.is_control() => out.push(c),
            _ => {}
        }
    }
    out
}

/// Make any external string safe to place in the frame: strip ANSI/OSC and
/// control characters, expand tabs, and optionally flatten newlines.
///
/// Worker names, tasks and paths come from state files and config, so they
/// must be treated as untrusted display data.
pub fn display_safe(input: &str, keep_newlines: bool) -> String {
    let cleaned = sanitize_terminal_text(input);
    let mut out = String::with_capacity(cleaned.len());
    for ch in cleaned.chars() {
        match ch {
            '\n' if keep_newlines => out.push('\n'),
            '\n' => out.push(' '),
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    out
}

pub fn char_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp == 0 || ch.is_control() {
        return 0;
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
    let chars: Vec<char> = s.chars().collect();
    let mut width = 0;
    let mut i = 0;
    while i < chars.len() {
        let (w, next) = cluster_at(&chars, i);
        width += w;
        i = next;
    }
    width
}

/// One rendered glyph starting at `chars[i]`: the base character plus the
/// variation selectors, skin tones and ZWJ continuations a terminal folds
/// into the same cell cluster. Returns the cluster's width in columns and
/// the index just past it.
///
/// `display_width` and `clip` must walk identical clusters, or clipped text
/// is wider than the budget the caller clipped it against.
fn cluster_at(chars: &[char], i: usize) -> (usize, usize) {
    let cp = chars[i] as u32;
    // Regional indicators pair into one flag glyph (2 columns total).
    if (0x1f1e6..=0x1f1ff).contains(&cp) {
        let paired = i + 1 < chars.len() && (0x1f1e6..=0x1f1ff).contains(&(chars[i + 1] as u32));
        return (2, i + if paired { 2 } else { 1 });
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
        } else if next == 0xfe0e {
            j += 1;
        } else if (0x1f3fb..=0x1f3ff).contains(&next) {
            j += 1;
        } else if next == 0x200d && j + 1 < chars.len() {
            // A ZWJ joins the next glyph, so both count once. When the
            // character after the ZWJ is a space or a control code - which
            // is exactly what padding appends - swallowing it would report
            // a column the terminal never draws, and `pad_right` overflowed
            // its budget by one cell.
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
    (w, j)
}

pub fn visible_width(s: &str) -> usize {
    // Route through the same sanitizer the renderer uses: stripping only
    // CSI left OSC titles and other escape strings counted as visible cells.
    display_width(&sanitize_terminal_text(s))
}

pub fn clip(s: &str, max_width: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut used = 0;
    let mut i = 0;
    while i < chars.len() {
        let (w, j) = cluster_at(&chars, i);
        if used + w > max_width {
            break;
        }
        out.extend(chars[i..j].iter());
        used += w;
        i = j;
    }
    out
}

pub fn pad_right(s: &str, width: usize) -> String {
    let clipped = clip(s, width);
    let mut out = clipped.clone();
    let used = display_width(&clipped);
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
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
    // Build the tail with a column budget, not a character count: wide glyphs
    // would otherwise overflow the reserved space.
    let budget = max.saturating_sub(3);
    let mut tail = String::new();
    let mut used = 0;
    for ch in path.chars().rev() {
        let w = char_width(ch);
        if used + w > budget {
            break;
        }
        tail.insert(0, ch);
        used += w;
    }
    // Hard-clip the final string: the three dots plus the tail must never
    // exceed the requested column budget.
    clip(&format!("...{}", tail), max)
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
            format!("{} exists and is not a directory", path.display()),
        )),
        Err(_) => fs::create_dir_all(path),
    }
}

pub fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    // A unique temp name keeps concurrent mx processes from writing the same
    // file. sync_all means a crash leaves either the old or the new state.
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), random_id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    if let Some(parent) = path.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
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

#[cfg(test)]
mod tests {
    use super::*;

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
            assert!(!count.is_empty() && count.chars().all(|c| c.is_ascii_digit()), "{v}");
            assert!(hash.len() >= 6 && hash.chars().all(|c| c.is_ascii_hexdigit()), "{v}");
            assert!(tail.is_none() || tail == Some("dirty"), "{v}");
            assert!(parts.next().is_none(), "{v}");
        }
    }

    #[test]
    fn slugify_folds_accents_and_falls_back() {
        assert_eq!(slugify("Réviewer Nord"), "reviewer-nord");
        // Non-Latin input has no ASCII form; the fallback is what makes
        // session_slug append its hash suffix.
        assert_eq!(slugify("日本語"), "agent");
    }

    #[test]
    fn ensure_dir_rejects_a_regular_file() {
        let dir = std::env::temp_dir().join(format!("mx-ensure-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        fs::write(&file, "x").unwrap();
        assert!(ensure_dir(&file).is_err());
        assert!(ensure_dir(&dir.join("sub/dir")).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn visible_width_ignores_escape_strings() {
        assert_eq!(visible_width("\x1b]0;title\x07hello"), 5);
        assert_eq!(visible_width("\x1b[31mred\x1b[0m"), 3);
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

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
