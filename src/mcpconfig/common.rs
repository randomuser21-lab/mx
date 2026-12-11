//! Shared helpers for the per-harness MCP wiring: the mx binary path, the
//! locked read-merge-write primitives, JSON/TOML serialization and the small
//! identity/merge utilities every harness driver reuses.
use std::fmt::Write as _;
use crate::registry::{self, Json};
use crate::util::{atomic_write, display_safe};
use std::path::{Path, PathBuf};

pub(crate) fn mx_binary() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mx"))
}

/// Read a user-owned config file, treating a missing file as empty but
/// propagating any other I/O or UTF-8 error. The old `unwrap_or_default()`
/// silently turned a read failure into an empty file, which the caller then
/// overwrote with a minimal doc — total loss of the user's other servers and
/// keys. A missing file is the only case that means "start fresh".
pub(crate) fn read_or_empty(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!(
            "cannot read {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
    }
}

/// Advisory lock guarding one config file's read-merge-write. Returned as the
/// held lock file: it releases on drop. A project file uses a sidecar
/// `<path>.lock`; a user-level file uses a global `state_home()/locks/<hash>.lock`
/// so two spawns in *different* projects still serialise on the one file they
/// share (a per-project `registry::lock` would not). The lock is a separate
/// inode from the config, so the atomic rename that writes the config never
/// swaps the locked file out from under a waiter.
pub(crate) fn lock_config(path: &Path, user_level: bool) -> Result<std::fs::File, String> {
    let lock_path = if user_level {
        let canonical = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => parent
                .canonicalize()
                .map_or_else(|_| path.to_path_buf(), |p| p.join(name)),
            _ => path.to_path_buf(),
        };
        let hash = crate::util::fnv1a(&canonical.to_string_lossy());
        crate::util::state_home()
            .join("locks")
            .join(format!("mcpconfig-{hash:016x}.lock"))
    } else {
        let mut name = path.as_os_str().to_os_string();
        name.push(".lock");
        PathBuf::from(name)
    };
    if let Some(dir) = lock_path.parent() {
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| {
            format!(
                "cannot open {}: {}",
                display_safe(&lock_path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    registry::lock_file(&file).map_err(|e| {
        format!(
            "cannot lock {}: {}",
            display_safe(&lock_path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(file)
}

/// Two-space JSON, matching what `pi mcp add` writes. Kept local because the
/// registry serializer is deliberately compact for line-framed output.
pub(crate) fn json_pretty(value: &Json, depth: usize) -> String {
    let pad = "  ".repeat(depth + 1);
    let close = "  ".repeat(depth);
    match value {
        Json::Array(items) if items.is_empty() => "[]".to_string(),
        Json::Array(items) => format!(
            "[\n{}{}\n{}]",
            pad,
            items
                .iter()
                .map(|v| json_pretty(v, depth + 1))
                .collect::<Vec<_>>()
                .join(&format!(",\n{pad}")),
            close
        ),
        Json::Object(items) if items.is_empty() => "{}".to_string(),
        Json::Object(items) => format!(
            "{{\n{}{}\n{}}}",
            pad,
            items
                .iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    registry::json_string(k),
                    json_pretty(v, depth + 1)
                ))
                .collect::<Vec<_>>()
                .join(&format!(",\n{pad}")),
            close
        ),
        other => other.to_json(),
    }
}

/// Key identifying one worker incarnation in per-worker wiring files
/// (the Codex profile layer, Claude's per-worker MCP json).
///
/// A named worker is scoped by the project root: the old bare worker name
/// let two projects running a `reviewer` share one global Codex profile
/// (`mx-reviewer`), so whichever spawned last owned the trust entry and
/// forgetting one purged the other's profile. The root is canonicalised
/// (falling back to the path as given), like `util::project_key`, so two
/// spellings of the same project keep one key; distinct roots collide
/// only on an FNV-1a 64-bit hash collision, the same accepted risk as
/// every other project key in this codebase. Downstream `slugify` never
/// truncates, so the fixed-width hex suffix reaches the filename intact.
///
/// The blank-worker branch is the legacy spelling and is kept
/// byte-for-byte: unnamed Claude files already derive from it, and real
/// roots reach this function canonicalised (`cli::resolve_root`), so
/// moving it would only orphan those files.
pub(crate) fn session_key(worker: &str, root: &Path) -> String {
    if worker.trim().is_empty() {
        format!(
            "project-{}",
            crate::util::fnv1a(&root.display().to_string())
        )
    } else {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        format!(
            "{}-{:016x}",
            worker,
            crate::util::fnv1a(&canonical.display().to_string())
        )
    }
}

/// Arguments that tell `mx mcp` which worker it belongs to. A blank worker
/// means the entry was installed outside a worker: there is no identity to
/// report, so `--self` is omitted rather than passed empty.
pub(crate) fn identity_args(root: &Path, worker: &str, parent: &str, socket: &str) -> Vec<String> {
    let mut args = vec![
        "mcp".to_string(),
        "--root".to_string(),
        root.display().to_string(),
    ];
    if !socket.trim().is_empty() {
        args.push("--socket".to_string());
        args.push(socket.to_string());
    }
    if !worker.trim().is_empty() {
        args.push("--self".to_string());
        args.push(worker.to_string());
    }
    if !parent.trim().is_empty() {
        args.push("--parent".to_string());
        args.push(parent.to_string());
    }
    args
}

pub(crate) fn toml_string(s: &str) -> String {
    // Escape `\`, `"`, and every control character. TOML forbids raw control
    // chars (U+0000–U+001F, U+007F) in basic strings, and a raw newline would
    // terminate the value and inject arbitrary keys. `\b`, `\t`, `\n`, `\f`,
    // `\r` have short escapes; the rest use `\uXXXX`.
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn object_get_mut<'a>(
    items: &'a mut [(String, Json)],
    key: &str,
) -> Option<&'a mut Json> {
    items.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Merge an `mx` server into an `mcpServers` document, keeping every other
/// server and top-level key. The file is user-owned, so invalid JSON is
/// reported instead of replaced.
pub(crate) fn merge_mcp_server(
    path: &Path,
    user_level: bool,
    entry: Json,
) -> Result<PathBuf, String> {
    if let Some(dir) = path.parent() {
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
    }
    // Hold the per-file lock (global for a user-level file) across the
    // read-merge-write so concurrent spawns cannot lose each other's entry.
    let _lock = lock_config(path, user_level)?;
    let existing = read_or_empty(path)?;
    let mut parsed = if existing.trim().is_empty() {
        Json::Object(Vec::new())
    } else {
        Json::parse(&existing).map_err(|e| {
            format!(
                "{}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e, false)
            )
        })?
    };
    let top = parsed.as_object_mut().ok_or_else(|| {
        format!(
            "{}: expected a JSON object",
            display_safe(&path.display().to_string(), false)
        )
    })?;
    let servers = if let Some(value) = object_get_mut(top, "mcpServers") {
        value
            .as_object_mut()
            .ok_or_else(|| {
                format!(
                    "{}: expected \"mcpServers\" to be an object",
                    display_safe(&path.display().to_string(), false)
                )
            })?
    } else {
        top.push(("mcpServers".into(), Json::Object(Vec::new())));
        object_get_mut(top, "mcpServers")
            .and_then(Json::as_object_mut)
            .expect("mcpServers was just inserted as an object")
    };
    if let Some(slot) = object_get_mut(servers, "mx") {
        *slot = entry;
    } else {
        servers.push(("mx".into(), entry));
    }
    let body = format!("{}\n", json_pretty(&parsed, 0));
    atomic_write(path, &body).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path or socket may legally contain a newline or control char on Linux.
    /// Left raw it would terminate the TOML basic string and inject keys, so
    /// `toml_string` must escape it.
    #[test]
    fn toml_string_escapes_newlines_and_control_chars() {
        assert_eq!(toml_string("a\nb"), "\"a\\nb\"");
        assert_eq!(toml_string("a\rb"), "\"a\\rb\"");
        assert_eq!(toml_string("a\tb"), "\"a\\tb\"");
        assert_eq!(toml_string("a\u{0c}b"), "\"a\\fb\"");
        assert_eq!(toml_string("a\u{08}b"), "\"a\\bb\"");
        // Other control chars use the \uXXXX form; no raw newline survives.
        assert_eq!(toml_string("a\u{01}b"), "\"a\\u0001b\"");
        assert!(!toml_string("k = 1\ninject = 2").contains('\n'));
        // Nominal values are unchanged.
        assert_eq!(toml_string("/plain/path"), "\"/plain/path\"");
        assert_eq!(toml_string("a\\\"b"), "\"a\\\\\\\"b\"");
    }

    /// A named worker must be scoped by project root: two projects with a
    /// `reviewer` each previously shared the bare key `reviewer` (and
    /// therefore one global Codex profile). The same root must stay
    /// stable, and the blank-worker legacy spelling must not move.
    #[test]
    fn session_key_scopes_a_named_worker_by_project_root() {
        let root_a = crate::util::TempRoot::new("sesskey-a");
        let root_b = crate::util::TempRoot::new("sesskey-b");
        let a1 = session_key("reviewer", &root_a);
        let a2 = session_key("reviewer", &root_a);
        let b = session_key("reviewer", &root_b);
        assert_eq!(a1, a2, "same root must give a stable key");
        assert_ne!(a1, b, "same worker name in two roots must not collide");
        let suffix = a1
            .strip_prefix("reviewer-")
            .expect("named key keeps the worker name readable");
        assert_eq!(suffix.len(), 16, "hex root hash is fixed width: {suffix}");
        assert!(
            suffix.chars().all(|c| c.is_ascii_hexdigit()),
            "root hash must be hex: {suffix}"
        );
        assert_eq!(
            session_key("", &root_a),
            format!(
                "project-{}",
                crate::util::fnv1a(&root_a.display().to_string())
            ),
            "blank-worker legacy spelling must stay byte-for-byte"
        );
        assert_ne!(session_key("", &root_a), session_key("", &root_b));
    }
}
