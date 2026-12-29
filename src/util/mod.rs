//! Small, dependency-free utilities shared across the crate: slugs and hashes,
//! terminal sanitization, display-width measurement, shell quoting, atomic
//! writes, filesystem locations and time/version parsing.
//!
//! The implementation lives in submodules; everything is re-exported here so
//! call sites keep using `crate::util::X`.

mod file_stem;
mod fs;
mod id;
mod lock_file;
mod memory;
mod paths;
mod sanitize;
mod shell;
mod slug;
mod suggest;
mod time;
mod toml;
mod version;
mod width;

pub(crate) use file_stem::{file_stem, file_stem_into};
#[cfg(test)]
pub(crate) use file_stem::{file_stem_derivations, reset_file_stem_derivations};
pub(crate) use fs::{
    atomic_write, atomic_write_durable, ensure_dir, open_regular, O_NOFOLLOW, O_NONBLOCK,
};
pub(crate) use id::random_id;
pub(crate) use lock_file::{lock_file, lock_path, remove_idle_lock};
pub(crate) use memory::{limit_malloc_arenas, release_free_memory};
pub(crate) use paths::{
    env_describes_project, global_config_path, has_outbox_at, has_project_state, home_dir,
    mx_binary, outbox_path_into, outbox_path_into_buf, project_config_path, project_state_dir,
    remember_project_root, runtime_dir, session_key, shorten_path, socket_dir, state_home, uid,
    vanished_projects, which,
};
pub(crate) use sanitize::{display_safe, sanitize_terminal_text};
pub(crate) use shell::shell_quote;
pub(crate) use slug::{fnv1a, slug_fell_back, slugify, truncate_slug};
pub(crate) use suggest::did_you_mean;
pub(crate) use time::{human_age, now_secs, parse_rfc3339_secs};
pub(crate) use toml::toml_string;
pub(crate) use version::{parse_version, version};
#[cfg(test)]
pub(crate) use width::boundary_at;
// `char_width` is re-exported for the width tests only: after
// `tui::paint::forms::field_line` started measuring rendered clusters, nothing
// in a non-test build calls it here (`util::paths` imports it from `width`
// directly).
#[cfg(test)]
pub(crate) use width::char_width;
pub(crate) use width::{boundary_at_with_width, clip, cluster_len, display_width, push_display};

/// Whether the suite runs as root, which no permission bit stops. A test that
/// needs a refused write calls this, and skips what it cannot show.
#[cfg(test)]
pub(crate) fn running_as_root(skipped: &str) -> bool {
    let root = uid() == 0;
    if root {
        eprintln!("SKIPPED: {skipped}: root ignores permission bits");
    }
    root
}

/// Run the test `path` (`module::tests::name`) again, alone in a child process,
/// and check that it passed there. True in that child, where the body runs.
///
/// The environment and the working directory belong to the whole process, and
/// `cargo test` runs the tests as threads of one: a test that changes them would
/// change them under every other test that reads them.
#[cfg(test)]
pub(crate) fn in_own_process(path: &str) -> bool {
    const CHILD: &str = "MX_TEST_OWN_PROCESS";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", path, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .expect("run the test in a child process");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        // A path that names no test runs none, and that is a success too.
        out.status.success() && text.contains("1 passed"),
        "{path}:\n{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    false
}

/// A temp directory that removes itself when it is dropped.
///
/// Unit tests run on every `forge test`, so a test that leaks a directory per
/// run fills `/tmp` with megabytes within a week. The drop guard removes the
/// directory on every exit path, a panicking assertion included — a cleanup
/// call at the end of the test body does not. The state directory that mx keeps
/// for the directory as a project goes with it.
#[cfg(test)]
pub(crate) struct TempRoot(std::path::PathBuf);

#[cfg(test)]
impl TempRoot {
    /// Creates `<tmp>/mx-<prefix>-<pid>-<secs>`, clearing anything left over.
    pub(crate) fn new(prefix: &str) -> TempRoot {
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

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempRoot {
    fn drop(&mut self) {
        // First: its name is a hash of the canonical path, which must exist.
        let _ = std::fs::remove_dir_all(project_state_dir(&self.0));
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
