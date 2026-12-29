//! Where a worker's message log, cursor and outbound queue live on disk.

use crate::registry::{self, Worker};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `<root>/.mx/workers/<stem>.messages.jsonl`.
pub(crate) fn log_path(root: &Path, name: &str) -> PathBuf {
    let mut out = PathBuf::new();
    log_path_into(root, name, &mut out);
    out
}

/// [`log_path`] into a caller-owned buffer, reusing its allocation.
///
/// The borrowed form of the same path: the file stem is hashed into a scratch
/// `String` and pushed, so a caller that builds one path per worker keeps its
/// `PathBuf` instead of allocating a new one. It still allocates that scratch
/// `String` and resolves the workers directory per call; a caller doing this per
/// worker per pass (the dashboard's feed scan) uses [`log_component`] with
/// [`log_path_into_component`] instead, which allocates neither. The bytes are
/// exactly [`log_path`]'s.
pub(crate) fn log_path_into(root: &Path, name: &str, out: &mut PathBuf) {
    log_path_into_dir(&registry::workers_dir(root), name, &mut String::new(), out);
}

/// The `<stem>.messages.jsonl` path component, derived once per worker name.
///
/// A caller scanning the registry every 2 s derives this from the name (slug,
/// dash, 64-bit FNV in hex) and can keep the result next to its count memo;
/// re-deriving it for an unchanged worker on every pass is pure CPU work.
pub(crate) fn log_component(name: &str) -> Arc<str> {
    let mut component = String::new();
    registry::file_stem_into(name, &mut component);
    component.push_str(".messages.jsonl");
    Arc::from(component)
}

/// [`log_path`] against an already-resolved workers directory and an already
/// derived [`log_component`], reusing the caller's `PathBuf` allocation.
pub(crate) fn log_path_into_component(dir: &Path, component: &str, out: &mut PathBuf) {
    out.clear();
    out.push(dir);
    out.push(component);
}

/// [`log_path`] against an already-resolved workers directory.
///
/// `dir` is `registry::workers_dir(root)`, which canonicalizes the project
/// root: a caller walking many workers resolves it once per pass and hands it
/// here, with `stem` as the scratch for [`registry::file_stem_into`].
pub(crate) fn log_path_into_dir(dir: &Path, name: &str, stem: &mut String, out: &mut PathBuf) {
    // `file_stem_into` appends, so a reused scratch must be cleared first; the
    // suffix goes into the same component so the push stays a single path
    // segment (`<stem>.messages.jsonl`), not a `<stem>/.messages.jsonl` child.
    stem.clear();
    registry::file_stem_into(name, stem);
    stem.push_str(".messages.jsonl");
    out.clear();
    out.push(dir);
    out.push(stem.as_str());
}

/// `<root>/.mx/workers/<stem>.messages.jsonl.1`: the log [`crate::inbox::rotate_past`]
/// renamed aside when it reached `append::MESSAGE_LOG_MAX`, append-to-the-whole-name
/// style, the same way `crate::log` keeps one old diagnostics file.
pub(crate) fn rotated_log_path(root: &Path, name: &str) -> PathBuf {
    let mut rotated = log_path(root, name).as_os_str().to_owned();
    rotated.push(".1");
    PathBuf::from(rotated)
}

/// `<root>/.mx/workers/<stem>.messages.cursor`.
pub(crate) fn cursor_path(root: &Path, name: &str) -> PathBuf {
    registry::workers_dir(root).join(format!("{}.messages.cursor", registry::file_stem(name)))
}

/// The message-log cursor file for one (worker, reader) pair: the legacy
/// reader keeps [`cursor_path`]'s historical file, a named reader gets
/// `<stem>.messages.<reader-stem>.cursor` beside it -- the same keying the
/// inbox uses, so the two channels never share a reader's position.
pub(crate) fn cursor_path_for_reader(
    root: &Path,
    name: &str,
    reader: &crate::inbox::ReaderKey,
) -> PathBuf {
    match reader.named_stem() {
        Some(reader_stem) => registry::workers_dir(root).join(format!(
            "{}.messages.{}.cursor",
            registry::file_stem(name),
            reader_stem
        )),
        None => cursor_path(root, name),
    }
}

/// File name of the outbound queue, which every drain leftover's name contains
/// (`crate::messages::reclaim`).
pub(crate) const MAILDROP_FILE: &str = "MESSAGES.jsonl";

/// `<worker dir>/sandbox/<component>/MESSAGES.jsonl`: the outbound queue a
/// worker can write. The host moves each line into the recipient's
/// log (`drain_maildrops`) and removes the queue.
pub(crate) fn maildrop_path(worker: &Worker) -> PathBuf {
    let mut out = PathBuf::new();
    maildrop_path_into(worker, &mut out);
    out
}

/// [`maildrop_path`] into a caller-owned buffer, reusing its allocation.
///
/// `drain_maildrops` builds one path per worker per pass, and the common case
/// (no queue) only needs it for the existence check: refilling one scratch
/// `PathBuf` per worker keeps that pass free of a fresh allocation per worker.
/// The bytes are exactly [`maildrop_path`]'s.
pub(crate) fn maildrop_path_into(worker: &Worker, out: &mut PathBuf) {
    // Reuse the outbox path's buffer, then swap the file name in place, so no
    // second `PathBuf` is allocated per worker per drain pass.
    crate::inbox::outbox_path_into_buf(&worker.name, &worker.dir, out);
    out.set_file_name(MAILDROP_FILE);
}
