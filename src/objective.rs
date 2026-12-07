//! The one document a set of workers shares.
//!
//! An objective is a slug plus a file: `.mx/objectives/<slug>.md`
//! holds the goal and the acceptance criteria, and every worker spawned with
//! `--objective <slug>` gets its text in its brief and carries the slug in its
//! record. The file is written by the orchestrator, never by mx at spawn time,
//! so a team that is already running cannot have its shared goal rewritten
//! under it; re-running `mx objective write` is what changes it.
//!
//! `.mx` may be read-only to a worker, so the file is readable from
//! any worker (and the brief reproduces it in full anyway).

use crate::util::{atomic_write, display_safe, ensure_dir, fnv1a, project_state_dir, slugify};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Cap on the text folded into a worker's brief. The brief travels as an
/// argument and an environment variable, so a runaway objective must not be
/// able to push a spawn past the argv limit.
pub(crate) const MAX_BRIEF_CHARS: usize = 2000;

/// Directory holding one Markdown file per objective.
pub(crate) fn dir(root: &Path) -> PathBuf {
    project_state_dir(root).join("objectives")
}

/// Filesystem form of an objective name: `De-risk mx` and `de-risk-mx` are the
/// same objective, so `--objective` accepts either and both land here.
///
/// A name whose slug runs past 40 characters is cut and the cut carries a short
/// hash of the whole slug, so two long names sharing a prefix do not share one
/// file (and `--force` cannot rewrite another team's objective). Same shape as
/// [`crate::registry::file_stem`]; the hash is over the folded slug, so the two
/// spellings of one long name still fold together.
pub(crate) fn slug(name: &str) -> String {
    let full = slugify(name);
    match full.char_indices().nth(40) {
        None => full,
        Some((cut, _)) => {
            let stem = full[..cut].trim_end_matches('-');
            format!("{}-{:016x}", stem, fnv1a(&full))
        }
    }
}

pub(crate) fn path(root: &Path, slug: &str) -> PathBuf {
    dir(root).join(format!("{slug}.md"))
}

/// Write (or replace) an objective. Returns the path it wrote.
pub(crate) fn write(root: &Path, slug: &str, text: &str) -> Result<PathBuf, String> {
    if slug.trim().is_empty() {
        return Err("an objective needs a name".to_string());
    }
    let dir = dir(root);
    ensure_dir(&dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let path = path(root, slug);
    atomic_write(&path, text).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(path)
}

/// The objective text, truncated to `MAX_BRIEF_CHARS`. `None` when the file
/// does not exist, which is not an error: a parent may name an objective it
/// has not written down yet, and the worker still belongs to that objective.
pub(crate) fn read(root: &Path, slug: &str) -> Option<String> {
    if slug.trim().is_empty() {
        return None;
    }
    // The brief travels as an argument and an environment variable, and the
    // file is read at every spawn; a huge file or a symlink to one must not be
    // pulled into memory in full or travel into a brief.
    let path = path(root, slug);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return None;
    };
    if !meta.file_type().is_file() {
        return None;
    }
    // Bytes, not `read_to_string`: the cap can land inside a multibyte
    // character, and a strict decode of that prefix fails outright, which
    // silently dropped the whole objective instead of one character.
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    let raw = String::from_utf8_lossy(&bytes);
    let text = raw.trim_end_matches('\u{FFFD}').trim();
    if text.is_empty() {
        return Some(String::new());
    }
    if text.chars().count() <= MAX_BRIEF_CHARS {
        return Some(text.to_string());
    }
    let mut cut = text.chars().take(MAX_BRIEF_CHARS).collect::<String>();
    cut.push_str("\n[...truncated by mx; read the file in full]");
    Some(cut)
}

/// Every objective in the project, as (slug, path), sorted by slug.
pub(crate) fn list(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir(root)) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            out.push((stem.to_string(), path));
        }
    }
    out.sort();
    out
}

pub(crate) fn remove(root: &Path, slug: &str) -> Result<(), String> {
    let path = path(root, slug);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "no objective named `{}`",
            display_safe(slug, false)
        )),
        Err(e) => Err(format!(
            "cannot remove {}: {}",
            display_safe(&path.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> crate::util::TempRoot {
        crate::util::TempRoot::new(&format!("objective-{tag}"))
    }

    #[test]
    fn slug_folds_a_free_form_name() {
        assert_eq!(slug("De-risk mx"), "de-risk-mx");
        assert_eq!(slug("de_risk/mx"), "de-risk-mx");
        assert_eq!(slug(""), "worker");
    }

    #[test]
    fn write_then_read_round_trips_and_survives_a_missing_file() {
        let root = temp("round");
        assert_eq!(read(&root, "ship-it"), None);
        let path = write(&root, "ship-it", "goal: ship it\naccept: tests green\n").unwrap();
        assert!(path.ends_with("objectives/ship-it.md"));
        assert_eq!(
            read(&root, "ship-it").unwrap(),
            "goal: ship it\naccept: tests green"
        );
        // An empty objective is present but has no text.
        write(&root, "blank", "   \n").unwrap();
        assert_eq!(read(&root, "blank").unwrap(), "");
        // Re-writing replaces, and the file is the only state.
        write(&root, "ship-it", "goal: ship it twice\n").unwrap();
        assert_eq!(read(&root, "ship-it").unwrap(), "goal: ship it twice");
        assert_eq!(list(&root).len(), 2);
        remove(&root, "ship-it").unwrap();
        assert_eq!(read(&root, "ship-it"), None);
        assert!(remove(&root, "ship-it").is_err());
    }

    #[test]
    fn a_huge_objective_is_truncated_in_the_brief_not_dropped() {
        let root = temp("huge");
        let text = "x".repeat(MAX_BRIEF_CHARS + 50);
        write(&root, "big", &text).unwrap();
        let read_back = read(&root, "big").unwrap();
        assert!(read_back.starts_with(&"x".repeat(100)));
        assert!(read_back.ends_with("[...truncated by mx; read the file in full]"));
        assert!(read_back.chars().count() < text.chars().count());
    }

    #[test]
    fn a_symlinked_objective_is_not_read() {
        let root = crate::util::TempRoot::new("objective-symlink");
        let dir = dir(&root);
        fs::create_dir_all(&dir).unwrap();
        let host = root.join("host.txt");
        fs::write(&host, "host secret").unwrap();
        std::os::unix::fs::symlink(&host, dir.join("evil.md")).unwrap();
        assert_eq!(read(&root, "evil"), None);
    }

    #[test]
    fn a_cut_inside_a_multibyte_character_keeps_the_objective() {
        let root = temp("utf8-cut");
        // 40k two-byte characters overflow the 64 KiB read by exactly one
        // byte, so the cap lands inside the last `é`.
        let text = "é".repeat(40_000);
        write(&root, "wide", &text).unwrap();
        let read_back = read(&root, "wide").expect("the objective must not vanish");
        assert!(!read_back.contains('\u{FFFD}'), "a half character survived");
        assert!(read_back.starts_with("é"));
        assert!(read_back.contains("truncated by mx"));
    }
}
