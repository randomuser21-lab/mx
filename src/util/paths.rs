//! Filesystem locations: config/state dirs, project stores and path shortening.

use super::slug::{fnv1a, slugify};
use super::width::{boundary_at, char_width, clip, display_width};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub(super) fn config_dir() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("mx")
}

pub(crate) fn global_config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Where the global (cross-project) state lives.
///
/// `MX_STATE_HOME` overrides the root (tests and the rare user who wants the
/// store elsewhere); otherwise it is `~/.mx`. This is deliberately a
/// *global* location: a project's workers, transcripts and status survive the
/// deletion of the project folder, because they never lived inside it.
pub(crate) fn state_home() -> PathBuf {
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
        .map_or_default(|n| n.to_string_lossy().to_string());
    let hash = fnv1a(&abs.to_string_lossy());
    let slug = slugify(&name);
    if slug == "worker" {
        format!("{hash:016x}")
    } else {
        format!("{slug}-{hash:016x}")
    }
}

/// Whether the per-project store is the historical local layout
/// (`root/.mx`) instead of the shipped global default.
///
/// The default delivered by the binary is global; only an explicit
/// `MX_STATE_MODE=local` opts into the local layout. Unit tests compiled
/// with `cfg(test)` default to local so they never touch the real
/// `~/.mx`; the shipped binary (and the integration tests that run it)
/// default to the global store. This is the one place that decision
/// lives: config paths, `mx config`/`mx doctor` output and the
/// "local config ignored" warning all read it from here.
pub(crate) fn state_mode_is_local() -> bool {
    match env::var_os("MX_STATE_MODE") {
        Some(v) => v.to_string_lossy() == "local",
        None => cfg!(test),
    }
}

/// The per-project state directory, global unless `MX_STATE_MODE=local`.
///
/// In local mode the store is `root/.mx` (the historical layout, kept
/// for the test suite and for anyone who wants the data to live with the
/// project). The default is global: `state_home()/projects/<key>`.
pub(crate) fn project_state_dir(root: &Path) -> PathBuf {
    if state_mode_is_local() {
        return root.join(".mx");
    }
    project_store_dir(root)
}

/// The global per-project store directory (`state_home()/projects/<key>`),
/// regardless of `MX_STATE_MODE`. `master` reads this store directly, so it
/// must recover a project root by comparing against it, not against the
/// local `root/.mx` that `project_state_dir` returns in local mode.
pub(crate) fn project_store_dir(root: &Path) -> PathBuf {
    state_home().join("projects").join(project_key(root))
}

/// The project config file actually in effect for `root`.
///
/// In the shipped global default this is
/// `state_home()/projects/<key>/config.toml`, *not*
/// `<root>/.mx/config.toml`; the local path is used only with
/// `MX_STATE_MODE=local`. Every message that points the user at the
/// project config must print this path, never a hardcoded `.mx/...`.
pub(crate) fn project_config_path(root: &Path) -> PathBuf {
    project_state_dir(root).join("config.toml")
}

/// The historical local project config location, `<root>/.mx/config.toml`.
/// In global mode this file is only a project-root marker for
/// `resolve_root`; it is not loaded.
pub(crate) fn local_project_config_path(root: &Path) -> PathBuf {
    root.join(".mx").join("config.toml")
}

/// The local project config file when it exists but will *not* be
/// loaded: global mode (the shipped default) with a
/// `<root>/.mx/config.toml` on disk. `None` in local mode (where the
/// file is the config in effect), when no such file exists, or when
/// the path in effect happens to be the local file anyway.
pub(crate) fn ignored_local_project_config_path(root: &Path) -> Option<PathBuf> {
    if state_mode_is_local() {
        return None;
    }
    let local = local_project_config_path(root);
    if local == project_config_path(root) || !local.is_file() {
        return None;
    }
    Some(local)
}

pub(crate) fn shorten_path(path: &str, max: usize) -> String {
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

/// `XDG_RUNTIME_DIR` (usually `/run/user/<uid>`), for the `{runtime}` placeholder.
/// Empty when the session did not set it.
pub(crate) fn runtime_dir() -> String {
    std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_default()
}

/// Directory holding the per-user tmux sockets.
pub(crate) fn socket_dir() -> PathBuf {
    // tmux places its per-user sockets under TMPDIR (usually /tmp) in a
    // directory named after the uid.
    let base = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty()).map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    base.join(format!("tmux-{}", uid()))
}

/// Effective uid, read from /proc so mx needs no libc dependency.
pub(crate) fn uid() -> u32 {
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

/// Locate an executable on `PATH`, or a direct path if it contains `/`.
pub(crate) fn which(command: &str) -> Option<PathBuf> {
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
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The mx binary this process is running from, for the places that must name it
/// outside a spawn (`MX_BIN`, a per-worker profile the harness loads later).
pub(crate) fn mx_binary() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mx"))
}

/// Key identifying one worker incarnation in the per-worker files a harness
/// loads later (the Codex profile layer, Claude's per-worker json).
///
/// A named worker is scoped by the project root: a bare worker name let two
/// projects running a `reviewer` share one global Codex profile
/// (`mx-reviewer`), so whichever spawned last owned the trust entry and
/// forgetting one purged the other's profile. The root is canonicalised
/// (falling back to the path as given), like [`project_key`], so two spellings
/// of the same project keep one key; distinct roots collide only on an FNV-1a
/// 64-bit hash collision, the same accepted risk as every other project key in
/// this codebase. Downstream `slugify` never truncates, so the fixed-width hex
/// suffix reaches the filename intact.
///
/// The blank-worker branch is the legacy spelling and is kept byte-for-byte:
/// unnamed Claude files already derive from it, and real roots reach this
/// function canonicalised (`cli::resolve_root`), so moving it would only orphan
/// those files.
pub(crate) fn session_key(worker: &str, root: &Path) -> String {
    if worker.trim().is_empty() {
        format!("project-{}", fnv1a(&root.display().to_string()))
    } else {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        format!(
            "{}-{:016x}",
            worker,
            fnv1a(&canonical.display().to_string())
        )
    }
}

/// `<worker dir>/sandbox/<component>/OUTBOX.jsonl`.
///
/// The component is a path component, and a worker name deliberately allows `/`
/// (a team may name members `api/v1`), so anything that is not already a single
/// safe component is replaced by the derived file stem: unique per name and
/// free of separators, so the inbox and `submit-result` cannot read or write
/// outside the worker's directory.
///
/// It lives here rather than in `inbox` because the registry has to answer
/// `has_outbox` for a record it is serialising, and a data module asking the
/// outbox reader about a path was the `registry -> inbox` back-edge the
/// architecture audit named.
pub(crate) fn outbox_path_into(name: &str, dir: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    outbox_path_into_buf(name, dir, &mut out);
    out
}

/// [`outbox_path_into`] into a caller-owned buffer, reusing its allocation.
/// A caller that builds one path per worker per pass clears and refills one
/// scratch `PathBuf` instead of allocating a fresh one per worker.
pub(crate) fn outbox_path_into_buf(
    name: &str,
    dir: &std::path::Path,
    out: &mut std::path::PathBuf,
) {
    let component = if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\'])
    {
        std::borrow::Cow::Owned(super::file_stem::file_stem(name))
    } else {
        std::borrow::Cow::Borrowed(name)
    };
    out.clear();
    out.push(dir);
    out.push("sandbox");
    out.push(component.as_ref());
    out.push("OUTBOX.jsonl");
}

/// True when an outbox file exists, even an empty one.
///
/// `symlink_metadata`, not `is_file` (which follows symlinks), for parity with
/// the channel reader and appender: a worker that planted a dangling symlink
/// must not report `has_outbox:true` while read and append refuse it.
pub(crate) fn has_outbox_at(path: &std::path::Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_file(),
        Err(_) => false,
    }
}
