//! Turn an optional explicit root into a resolved project root: explicit path,
//! `MX_PROJECT`, then a walk up to the nearest project marker.
//!
//! A marker identifies the *root*; it does not say which config file
//! is in effect. In the shipped global state mode the project config
//! lives in the global per-project store, so a `<root>/.mx` (or its
//! `config.toml`) found here is only a marker — `Config::load` warns
//! when such a local file exists but will be ignored (CF-01).

use crate::util;
use std::env;
use std::path::{Component, Path, PathBuf};

/// `state_only` says that the command needs mx's state for the project but not
/// the project's folder, so a root that was moved or deleted still resolves.
pub(super) fn resolve_root(explicit: Option<&str>, state_only: bool) -> Result<PathBuf, String> {
    if explicit.is_none() {
        // MX_PROJECT is the project that owns this agent session. It must win
        // over cwd: a harness may run a command from a subdirectory or from
        // outside the tree, and children must stay in the same orchestration.
        // Read and canonicalise it *before* cwd: a session whose cwd was
        // deleted still has a valid project to work in.
        if let Ok(project) = env::var("MX_PROJECT") {
            if !project.trim().is_empty() {
                let path = PathBuf::from(project.trim());
                return canonical_root(&path, state_only).map_err(|e| {
                    format!(
                        "invalid MX_PROJECT `{}`: {}",
                        util::display_safe(&path.display().to_string(), false),
                        util::display_safe(&e.to_string(), false)
                    )
                });
            }
        }
    }
    let start = match explicit {
        Some(p) => PathBuf::from(p),
        None => env::current_dir().map_err(|e| format!("cannot read current directory: {e}"))?,
    };
    let start = canonical_root(&start, state_only).map_err(|e| {
        format!(
            "cannot access {}: {}",
            util::display_safe(&start.display().to_string(), false),
            util::display_safe(&e.to_string(), false)
        )
    })?;
    // Walk up to the nearest project marker when no explicit root is given.
    if explicit.is_none() {
        let home = util::home_dir();
        let state_home = util::state_home();
        let mut cur = Some(start.as_path());
        while let Some(dir) = cur {
            if has_project_marker(dir, &state_home, home.as_deref()) {
                return Ok(dir.to_path_buf());
            }
            cur = dir.parent();
        }
    }
    Ok(start)
}

/// `path` in canonical form, which is what the state directory is keyed by. With
/// `state_only`, an absolute path to a folder that is gone resolves too, when mx
/// holds state for it: its workers may still run.
fn canonical_root(path: &Path, state_only: bool) -> std::io::Result<PathBuf> {
    path.canonicalize().or_else(|e| {
        if !state_only || !path.is_absolute() || e.kind() != std::io::ErrorKind::NotFound {
            return Err(e);
        }
        let gone = normalized_path(path);
        // The folder may have been reached through a symlink that still exists.
        let resolved = match (gone.parent().map(Path::canonicalize), gone.file_name()) {
            (Some(Ok(parent)), Some(name)) => Some(parent.join(name)),
            _ => None,
        };
        resolved
            .into_iter()
            .chain([gone])
            .find(|root| util::has_project_state(root))
            .ok_or(e)
    })
}

/// Whether `dir` carries a project marker. `.git` always counts (a file
/// included: that is the worktree/submodule pointer). A `.mx` *directory*
/// counts UNLESS it is the global state home (`~/.mx`, or
/// `$MX_STATE_HOME`): that directory is mx's own cross-project store, not
/// a project -- treating it as a marker made every marker-less folder
/// under `$HOME` (e.g. `~/kilo-proxy`) resolve to `$HOME` itself. The
/// home directory gets the same skip for its `.mx` even when a custom
/// state home points elsewhere: `$HOME/.mx` is the default state home's
/// usual location, never a project root marker on its own.
///
/// Comparisons go through `normalized_path`: the walk visits ancestors of
/// the canonicalised start, while `HOME` and `MX_STATE_HOME` arrive
/// verbatim from the environment -- possibly a symlink alias, a relative
/// path, or carrying `..` segments -- so a raw `Path` equality would miss
/// the very directories it is meant to skip.
fn has_project_marker(dir: &Path, state_home: &Path, home: Option<&Path>) -> bool {
    if dir.join(".git").exists() {
        return true;
    }
    let mx_dir = dir.join(".mx");
    if !mx_dir.is_dir() {
        return false;
    }
    if normalized_path(&mx_dir) == normalized_path(state_home) {
        return false;
    }
    home.is_none_or(|h| normalized_path(dir) != normalized_path(h))
}

/// Canonical form of `path` for comparison: the filesystem-canonicalised
/// path when it exists (resolving symlinks, `.`/`..` and relativity to
/// the cwd), otherwise a lexically normalised absolute path. The lexical
/// fallback only matters for paths that do not exist, which cannot be
/// the `.mx` directory just found by `is_dir`, so it never has to
/// resolve a symlink component to reach the right answer there.
fn normalized_path(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::RootDir | Component::Prefix(_) => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{has_project_marker, resolve_root};
    use crate::util::TempRoot;
    use std::env;
    use std::fs;
    use std::path::{Component, Path, PathBuf};

    fn mkdirs(root: &TempRoot, rel: &str) -> PathBuf {
        let path = Path::new(root.as_ref()).join(rel);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn state_home_mx_is_not_a_project_marker() {
        let root = TempRoot::new("resolve-root-state-home");
        let home = mkdirs(&root, "home");
        let state = mkdirs(&root, "home/.mx");
        assert!(!has_project_marker(&home, &state, Some(&home)));
        // `.git` at the same directory still counts.
        fs::create_dir_all(home.join(".git")).unwrap();
        assert!(has_project_marker(&home, &state, Some(&home)));
    }

    #[test]
    fn home_mx_is_skipped_even_with_a_custom_state_home() {
        let root = TempRoot::new("resolve-root-home-mx");
        let home = mkdirs(&root, "home");
        mkdirs(&root, "home/.mx");
        let elsewhere = Path::new(root.as_ref()).join("elsewhere-state");
        assert!(!has_project_marker(&home, &elsewhere, Some(&home)));
        assert!(has_project_marker(&home, &elsewhere, None));
    }

    #[test]
    fn ordinary_project_mx_counts() {
        let root = TempRoot::new("resolve-root-project");
        let proj = mkdirs(&root, "proj");
        let state = Path::new(root.as_ref()).join("state");
        assert!(!has_project_marker(&proj, &state, None));
        mkdirs(&root, "proj/.mx");
        assert!(has_project_marker(&proj, &state, None));
    }

    #[test]
    fn mx_file_is_not_a_project_marker_but_git_file_is() {
        let root = TempRoot::new("resolve-root-mx-file");
        let proj = mkdirs(&root, "proj-file");
        let state = Path::new(root.as_ref()).join("state");
        // `.mx` is a directory everywhere mx reads it (config, workers,
        // local state); a regular file by that name is not a marker.
        fs::write(proj.join(".mx"), b"not a directory").unwrap();
        assert!(!has_project_marker(&proj, &state, None));
        // A `.git` *file* is the legitimate worktree/submodule pointer.
        fs::write(proj.join(".git"), b"gitdir: elsewhere").unwrap();
        assert!(has_project_marker(&proj, &state, None));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_home_mx_is_not_a_project_marker() {
        let root = TempRoot::new("resolve-root-home-symlink");
        let real_home = mkdirs(&root, "real-home");
        mkdirs(&root, "real-home/.mx");
        let link_home = Path::new(root.as_ref()).join("link-home");
        std::os::unix::fs::symlink(&real_home, &link_home).unwrap();
        // `resolve_root` walks ancestors of the *canonicalised* start, so
        // `dir` is the real path while HOME / MX_STATE_HOME use the alias.
        let dir = real_home.canonicalize().unwrap();
        assert!(!has_project_marker(
            &dir,
            &link_home.join(".mx"),
            Some(&link_home)
        ));
        // And the reverse aliasing direction.
        assert!(!has_project_marker(
            &link_home,
            &real_home.join(".mx"),
            Some(&real_home)
        ));
    }

    /// `MX_PROJECT` must win over a cwd that no longer exists. The assertion
    /// runs in a child test process: changing this process's cwd would race
    /// every other unit test. Paths come from `TempRoot`, never a machine path.
    #[test]
    fn deleted_cwd_still_resolves_mx_project() {
        const CHILD: &str = "MX_TEST_DELETED_CWD_CHILD";
        if env::var_os(CHILD).is_some() {
            let root = TempRoot::new("resolve-root-deleted-cwd");
            let project = mkdirs(&root, "project").canonicalize().unwrap();
            let gone = mkdirs(&root, "gone");
            env::set_current_dir(&gone).unwrap();
            fs::remove_dir(&gone).unwrap();
            env::set_var("MX_PROJECT", &project);
            assert_eq!(resolve_root(None, false).unwrap(), project);
            return;
        }
        let out = std::process::Command::new(env::current_exe().unwrap())
            .arg("--exact")
            .arg("cli::resolve_root::tests::deleted_cwd_still_resolves_mx_project")
            .env(CHILD, "1")
            .output()
            .expect("run the deleted-cwd test in a child process");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn noncanonical_and_relative_state_home_is_not_a_project_marker() {
        let root = TempRoot::new("resolve-root-state-noncanon");
        let home = mkdirs(&root, "home");
        mkdirs(&root, "home/.mx");
        mkdirs(&root, "home/sub");
        // Absolute but non-canonical MX_STATE_HOME (`sub/../` segment).
        let via_dotdot = home.join("sub").join("..").join(".mx");
        assert!(!has_project_marker(&home, &via_dotdot, None));
        // Relative MX_STATE_HOME, as an env value like `../.mx` would be:
        // build the cwd-relative path to the same directory.
        let cwd = std::env::current_dir().unwrap();
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        let target = home.join(".mx").canonicalize().unwrap();
        let normal_parts = |p: &Path| {
            p.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let (cwd_parts, target_parts) = (normal_parts(&cwd), normal_parts(&target));
        let common = cwd_parts
            .iter()
            .zip(&target_parts)
            .take_while(|(a, b)| a == b)
            .count();
        let mut rel = PathBuf::new();
        for _ in common..cwd_parts.len() {
            rel.push("..");
        }
        for part in &target_parts[common..] {
            rel.push(part);
        }
        assert!(rel.is_relative());
        assert!(!has_project_marker(&home, &rel, None));
    }
}
