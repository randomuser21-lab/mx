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

use crate::util::{
    atomic_write, display_safe, ensure_dir, fnv1a, project_state_dir, slug_fell_back, slugify,
    O_NOFOLLOW, O_NONBLOCK,
};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Cap on the text folded into a worker's brief. The brief travels as an
/// argument and an environment variable, so a runaway objective must not be
/// able to push a spawn past the argv limit.
pub(crate) const MAX_BRIEF_CHARS: usize = 2000;

/// Largest objective document accepted on write, in bytes: the reader's own
/// cap (see [`read`]).
///
/// The invariant is "what can be written is what can be read back": a larger
/// document is silently cut by every reader, so an orchestrator could pipe a
/// long report into `mx objective write --stdin` and have its tail never reach
/// a single worker, with no warning. Refusing at exactly the reader's cap is
/// the point where the two halves still agree; anything above it is not a
/// document mx can fully share.
pub(crate) const MAX_OBJECTIVE_BYTES: usize = 64 * 1024;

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
/// `registry::file_stem`; the hash is over the folded slug, so the two
/// spellings of one long name still fold together.
pub(crate) fn slug(name: &str) -> String {
    // `slugify` falls back to `worker` when the name has no usable character,
    // so every non-latin objective (`日本`, `中国`) used to share one file and
    // `--force` let one team rewrite another's goal. A name that fell back
    // carries a short hash of the original, so distinct names stay distinct
    // while the plain spelling of `worker` keeps its slug.
    let full = if !name.trim().is_empty() && slug_fell_back(name) {
        format!("worker-{:016x}", fnv1a(name))
    } else {
        slugify(name)
    };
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
    // Refuse instead of truncating: silent truncation is the bug this bound
    // exists to prevent, and a cut document reads as a complete one to every
    // worker spawned from it. Nothing is written, so a refused write leaves an
    // existing objective of the same name intact.
    // A NUL byte cannot travel in argv (`Command::args` refuses it), and the
    // objective text is folded into every spawn's command line and into
    // `MX_BRIEF`: accepting one here would make every spawn from this objective
    // fail with a tmux `InvalidInput` instead of writing the document.
    if text.as_bytes().contains(&0) {
        return Err(format!(
            "objective `{}` contains a NUL byte, which cannot travel in a worker's brief",
            display_safe(slug, false)
        ));
    }
    if text.len() > MAX_OBJECTIVE_BYTES {
        return Err(format!(
            "objective `{}` is {} bytes, over the {} byte limit mx can read back; \
             split the document and write the part the team needs",
            display_safe(slug, false),
            text.len(),
            MAX_OBJECTIVE_BYTES
        ));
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

/// The objective text for a brief, truncated to `MAX_BRIEF_CHARS`. `None` when
/// the file does not exist, which is not an error: a parent may name an
/// objective it has not written down yet, and the worker still belongs to that
/// objective.
pub(crate) fn read(root: &Path, slug: &str) -> Option<String> {
    let text = read_document(root, slug)?;
    if text.chars().count() <= MAX_BRIEF_CHARS {
        return Some(text);
    }
    let mut cut = text.chars().take(MAX_BRIEF_CHARS).collect::<String>();
    cut.push_str("\n[...truncated by mx; read the file in full]");
    Some(cut)
}

/// The whole objective document, up to `MAX_OBJECTIVE_BYTES`; `None` as in
/// [`read`].
pub(crate) fn read_document(root: &Path, slug: &str) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    if slug.trim().is_empty() {
        return None;
    }
    // The brief travels as an argument and an environment variable, and the
    // file is read at every spawn; a huge file or a symlink to one must not be
    // pulled into memory in full or travel into a brief. The 64 KiB cap here
    // and `MAX_OBJECTIVE_BYTES` on write are deliberately the same number, so
    // an objective mx accepted is one mx can reproduce in full; this reader
    // stays bounded rather than erroring because a file written by an older mx
    // or dropped in by hand must still reach the workers, cut, not missing.
    let path = path(root, slug);
    // One open with `O_NOFOLLOW`: the previous check-then-open let a symlink
    // substituted between `symlink_metadata` and `File::open` be followed. The
    // descriptor is then the only thing judged — regular file, bounded read —
    // so there is no window left. `O_NONBLOCK` keeps a FIFO swapped in at the
    // path from blocking the spawn that reads it.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&path)
        .ok()?;
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    // Bytes, not `read_to_string`: the cap can land inside a multibyte
    // character, and a strict decode of that prefix fails outright, which
    // silently dropped the whole objective instead of one character.
    let mut bytes = Vec::new();
    file.take(MAX_OBJECTIVE_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let raw = String::from_utf8_lossy(&bytes);
    Some(raw.trim_end_matches('\u{FFFD}').trim().to_string())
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
        // Only what `read` can actually serve: a symlink (or a directory named
        // `x.md`) is refused there, so listing it here would advertise an
        // objective that `show` denies and `spawn --objective` silently leaves
        // empty. `read` re-checks on the open, so this filter is presentation.
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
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
        // A name with no usable character folds to the fallback, so it must
        // carry its own hash: two non-latin objectives used to share
        // `.mx/objectives/worker.md`, and `--force` let one rewrite the other.
        assert_ne!(slug("日本"), slug("中国"));
        assert!(slug("日本").starts_with("worker-"));
        assert_eq!(slug("worker"), "worker");
    }

    #[test]
    fn an_objective_carrying_a_nul_byte_is_refused() {
        let root = temp("nul");
        let err = write(&root, "nul", "goal: ok\0more").unwrap_err();
        assert!(err.contains("NUL"), "{err}");
        assert_eq!(read(&root, "nul"), None, "nothing may be written");
    }

    #[test]
    fn a_symlinked_objective_is_not_listed() {
        let root = crate::util::TempRoot::new("objective-list-symlink");
        write(&root, "real", "the goal").unwrap();
        let host = root.join("host.txt");
        fs::write(&host, "host secret").unwrap();
        std::os::unix::fs::symlink(&host, dir(&root).join("evil.md")).unwrap();
        let listed: Vec<String> = list(&root).into_iter().map(|(slug, _)| slug).collect();
        assert_eq!(
            listed,
            vec!["real".to_string()],
            "a symlink is not an objective"
        );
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
    fn an_objective_at_the_byte_cap_is_written_in_full() {
        let root = temp("byte-cap");
        let text = "x".repeat(MAX_OBJECTIVE_BYTES);
        write(&root, "full", &text).unwrap();
        // On disk, not the `read` return: the brief copy is cut to
        // `MAX_BRIEF_CHARS`, and that is a separate, expected bound.
        let len = fs::metadata(path(&root, "full")).unwrap().len();
        assert_eq!(len, MAX_OBJECTIVE_BYTES as u64);
    }

    #[test]
    fn an_objective_one_byte_over_the_cap_is_refused() {
        let root = temp("over-cap");
        let text = "x".repeat(MAX_OBJECTIVE_BYTES + 1);
        let err = write(&root, "too-big", &text).unwrap_err();
        assert!(err.contains("too-big"), "{err}");
        assert!(err.contains(&MAX_OBJECTIVE_BYTES.to_string()), "{err}");
        assert!(err.contains("byte"), "{err}");
        assert_eq!(read(&root, "too-big"), None);
    }

    #[test]
    fn a_refused_write_leaves_the_existing_objective_untouched() {
        let root = temp("keep-old");
        write(&root, "plan", "the goal the team agreed on").unwrap();
        let big = "y".repeat(MAX_OBJECTIVE_BYTES + 1);
        assert!(write(&root, "plan", &big).is_err());
        // A destructive refusal would be worse than the truncation it replaces.
        assert_eq!(read(&root, "plan").unwrap(), "the goal the team agreed on");
        assert_eq!(
            fs::metadata(path(&root, "plan")).unwrap().len(),
            "the goal the team agreed on".len() as u64
        );
    }

    #[test]
    fn an_oversized_objective_dropped_in_by_hand_stays_readable() {
        let root = temp("hand-dropped");
        // Written before the write bound existed (or with an editor): the
        // reader must still hand a worker the head of it, with the marker.
        let dir = dir(&root);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("legacy.md"),
            "z".repeat(MAX_OBJECTIVE_BYTES + 5000),
        )
        .unwrap();
        let read_back = read(&root, "legacy").unwrap();
        assert!(read_back.ends_with("[...truncated by mx; read the file in full]"));
        let marker = "[...truncated by mx; read the file in full]";
        assert_eq!(
            read_back.chars().count(),
            MAX_BRIEF_CHARS + 1 + marker.chars().count()
        );
    }

    #[test]
    fn a_cut_inside_a_multibyte_character_keeps_the_objective() {
        let root = temp("utf8-cut");
        // One ASCII byte then 32768 two-byte characters: the read cap (65536)
        // lands on the *first* byte of the last `é`, so the prefix really does
        // end mid-character and the lossy decode produces a U+FFFD to trim.
        // The previous fixture (40k `é` = 80000 bytes, even, aligned) decoded
        // cleanly and left the trim path untested. Deposited directly: `write`
        // refuses a document this large.
        let text = format!("a{}", "é".repeat(32_768));
        let dir = dir(&root);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("wide.md"), &text).unwrap();
        let read_back = read(&root, "wide").expect("the objective must not vanish");
        assert!(!read_back.contains('\u{FFFD}'), "a half character survived");
        assert!(read_back.starts_with("aé"));
        // The brief copy is the cap plus the marker, which only holds when the
        // half character was trimmed instead of counted or decoded into the
        // text.
        let marker = "\n[...truncated by mx; read the file in full]";
        assert_eq!(
            read_back.chars().count(),
            MAX_BRIEF_CHARS + marker.chars().count(),
            "the cut must land on whole characters"
        );
    }
}
