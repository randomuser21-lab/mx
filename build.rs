//! Bake a git-derived version into the binary.
//!
//! `mx --version` and the MCP `serverInfo` read `MX_VERSION`, which this
//! script composes from the Cargo version plus the commit count and short
//! hash, so the number changes with every commit. Without git (an exported
//! tarball or a vendored build) the Cargo version is used unchanged.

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
    let base = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let version = match (
        git(&["rev-list", "--count", "HEAD"]),
        git(&["rev-parse", "--short=8", "HEAD"]),
    ) {
        (Some(count), Some(hash)) => {
            let dirty = Command::new("git")
                .args(["status", "--porcelain"])
                .output()
                .map(|out| out.status.success() && !out.stdout.is_empty())
                .unwrap_or(false);
            // `git status` is only consulted when this script runs, and it
            // runs on HEAD/ref/index changes. The worktree index file is
            // what `git add`/`commit`/`checkout` rewrite, so watching it (and
            // declaring the source tree itself) keeps `.dirty` honest enough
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
    println!("cargo:rustc-env=MX_VERSION={}", version);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    // The `.dirty` suffix is only recomputed when this script runs. Watching
    // just HEAD and the branch ref made it stale for the ordinary
    // edit-build-review cycle: editing a source file changes neither. Watch
    // every source file (plus the directory, to catch new and deleted ones)
    // so the marker follows the worktree.
    for dir in ["src", "tests", "tools"] {
        println!("cargo:rerun-if-changed={}", dir);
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
