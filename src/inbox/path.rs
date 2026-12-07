//! The outbox path: `<worker dir>/sandbox/<component>/OUTBOX.jsonl`.
//!
//! The component is a path component, and `check_name` deliberately allows `/`
//! (a team may name members `api/v1`). Anything that is not already a single
//! safe component is replaced by the registry's derived file stem: unique per
//! name and free of separators, so the inbox and `submit-result` cannot read or
//! write outside the worker's directory.

use crate::registry::Worker;
use std::fs;
use std::path::{Path, PathBuf};

/// `<worker dir>/sandbox/<component>/OUTBOX.jsonl`.
pub(crate) fn outbox_path(worker: &Worker) -> PathBuf {
    outbox_path_into(&worker.name, &worker.dir)
}

/// [`outbox_path`] from a borrowed name and directory.
///
/// The common case (a name that is already a single safe path component)
/// borrows the worker's `Box<str>` name instead of allocating a `String` for
/// the component. A caller building one path per worker per pass should use
/// [`outbox_path_into_buf`] to reuse the `PathBuf` allocation as well; only a
/// name that has to be replaced by the registry's derived file stem allocates.
pub(crate) fn outbox_path_into(name: &str, dir: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    outbox_path_into_buf(name, dir, &mut out);
    out
}

/// [`outbox_path_into`] into a caller-owned buffer, reusing its allocation.
///
/// The buffer form of the same path: a caller that builds one path per worker
/// per pass (the dashboard's feed scan, the maildrop drain) clears and refills
/// one scratch `PathBuf` instead of allocating a fresh one per worker. The
/// bytes are exactly [`outbox_path_into`]'s.
pub(crate) fn outbox_path_into_buf(name: &str, dir: &Path, out: &mut PathBuf) {
    let component = if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\'])
    {
        std::borrow::Cow::Owned(crate::registry::file_stem(name))
    } else {
        std::borrow::Cow::Borrowed(name)
    };
    out.clear();
    out.push(dir);
    out.push("sandbox");
    out.push(component.as_ref());
    out.push("OUTBOX.jsonl");
}

/// True when the worker has an outbox file, even an empty one. Reported as
/// `has_outbox` by `mx worker list --json` and the MCP `list_workers` tool.
pub(crate) fn has_outbox(worker: &Worker) -> bool {
    // `symlink_metadata` (not `is_file`, which follows symlinks) for parity with
    // `read_channel` and `append_line_path`: a worker that planted a dangling
    // symlink must not report `has_outbox:true` while read/append refuse it.
    match fs::symlink_metadata(outbox_path(worker)) {
        Ok(meta) => meta.file_type().is_file(),
        Err(_) => false,
    }
}
