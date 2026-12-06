//! Small, dependency-free utilities shared across the crate: slugs and hashes,
//! terminal sanitization, display-width measurement, shell quoting, atomic
//! writes, filesystem locations and time/version parsing.
//!
//! The implementation lives in submodules; everything is re-exported here so
//! call sites keep using `crate::util::X`.

mod fs;
mod id;
mod memory;
mod paths;
mod sanitize;
mod shell;
mod slug;
mod time;
mod version;
mod width;

pub use fs::{atomic_write, atomic_write_durable, ensure_dir};
pub use id::random_id;
pub use memory::{limit_malloc_arenas, release_free_memory};
pub use paths::{
    config_dir, global_config_path, home_dir, project_config_path, project_state_dir,
    project_store_dir, runtime_dir, shorten_path, socket_dir, state_home, uid, which,
};
pub use sanitize::{display_safe, display_safe_into, sanitize_terminal_text};
pub use shell::{first_token, shell_quote};
pub use slug::{fnv1a, slugify, truncate_slug};
pub use time::{human_age, now_secs, parse_rfc3339_secs};
pub use version::{parse_version, version};
#[cfg(test)]
pub use width::boundary_at;
pub use width::{
    boundary_at_with_width, char_width, clip, cluster_len, display_width, push_display,
};

/// A temp directory that removes itself when it is dropped.
///
/// Unit tests run on every `cargo test`, so a test that leaks a directory per
/// run fills `/tmp` with megabytes within a week. The drop guard removes the
/// directory on every exit path, a panicking assertion included — a cleanup
/// call at the end of the test body does not.
#[cfg(test)]
pub struct TempRoot(std::path::PathBuf);

#[cfg(test)]
impl TempRoot {
    /// Creates `<tmp>/mx-<prefix>-<pid>-<secs>`, clearing anything left over.
    pub fn new(prefix: &str) -> TempRoot {
        let dir = std::env::temp_dir().join(format!(
            "mx-{}-{}-{}",
            prefix,
            std::process::id(),
            now_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        TempRoot(dir)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
impl std::ops::Deref for TempRoot {
    type Target = std::path::PathBuf;
    fn deref(&self) -> &std::path::PathBuf {
        &self.0
    }
}

#[cfg(test)]
impl AsRef<std::path::Path> for TempRoot {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
mod tests;