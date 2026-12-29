//! Bake a git-derived version into the binary.
//!
//! `mx --version` reads `MX_VERSION`, which this script composes from the
//! Cargo version plus the commit count and short hash, so the number changes
//! with every commit. Without git (an exported tarball or a vendored build)
//! the Cargo version is used unchanged.
//!
//! The `.dirty` suffix marks a non-pristine worktree (`git status
//! --porcelain`, untracked files included). Under the reproducible-builds
//! convention, a valid `SOURCE_DATE_EPOCH` (a non-negative integer) drops
//! that suffix: the version then depends only on the committed tree
//! (base, count, hash), never on worktree state, so the same tree stamps
//! the same version whenever and wherever it is built. The variable is
//! declared with `rerun-if-env-changed` so toggling it restamps.

use std::path::PathBuf;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn main() {
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let reproducible = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .is_some_and(|epoch| epoch >= 0);
    let base = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let version = match (
        git(&["rev-list", "--count", "HEAD"]),
        git(&["rev-parse", "--short=8", "HEAD"]),
    ) {
        (Some(count), Some(hash)) => {
            // Untracked files count: `--porcelain` lists them, so any
            // non-pristine tree is `.dirty` -- unless a valid
            // SOURCE_DATE_EPOCH asks for a reproducible stamp (module docs).
            let dirty = !reproducible
                && Command::new("git")
                    .args(["status", "--porcelain"])
                    .output()
                    .is_ok_and(|out| out.status.success() && !out.stdout.is_empty());
            // `.dirty` is only recomputed when this script reruns. The
            // watches below -- the source tree, HEAD and its ref, and the
            // git index that `git add` rewrites -- keep the marker honest
            // for the common edit-build-review cycle.
            format!(
                "{}+{}.{}{}",
                base,
                count,
                hash,
                if dirty { ".dirty" } else { "" }
            )
        }
        _ => base,
    };
    println!("cargo:rustc-env=MX_VERSION={version}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    // The `.dirty` suffix is only recomputed when this script runs. Watching
    // just HEAD and the branch ref made it stale for the ordinary
    // edit-build-review cycle: editing a source file changes neither. Watch
    // every source file (plus the directory, to catch new and deleted ones)
    // so the marker follows the worktree. Only existing paths: cargo reruns the
    // script, and rebuilds the crate, on every command for a missing one.
    for dir in ["src", "tests"] {
        println!("cargo:rerun-if-changed={dir}");
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
            }
        }
    }
    // Rebuild the version when the commit changes. `git rev-parse` finds the
    // real git directory, which matters in a worktree where `.git` is a file.
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]).map(PathBuf::from) {
        for candidate in [dir.join("HEAD"), dir.join("logs/HEAD")] {
            if candidate.exists() {
                println!("cargo:rerun-if-changed={}", candidate.display());
            }
        }
        // `git add` (and `git rm`/`checkout`) rewrites the index, which is
        // what flips this worktree between staged-clean and dirty without
        // touching HEAD or any source file. `--git-path index` resolves
        // it worktree-aware -- a linked worktree's index lives under
        // `.git/worktrees/<name>/`, not in the main `.git/` -- and honours
        // `GIT_INDEX_FILE`; fall back to `<git-dir>/index` if an older git
        // lacks `--path-format`.
        let index = git(&["rev-parse", "--path-format=absolute", "--git-path", "index"])
            .map_or_else(|| dir.join("index"), PathBuf::from);
        if index.exists() {
            println!("cargo:rerun-if-changed={}", index.display());
        }
        // A commit moves the branch ref, not HEAD itself.
        if let Ok(head) = std::fs::read_to_string(dir.join("HEAD")) {
            if let Some(reference) = head.trim().strip_prefix("ref: ") {
                let path = dir.join(reference);
                if path.exists() {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
            }
        }
    }
}
