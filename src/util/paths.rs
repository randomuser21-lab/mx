//! Filesystem locations: config/state dirs, project stores and path shortening.

use super::slug::{fnv1a, slugify};
use super::width::{boundary_at, char_width, clip, display_width};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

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

/// Locate an executable on `PATH`, or a direct path if it contains `/`.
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
