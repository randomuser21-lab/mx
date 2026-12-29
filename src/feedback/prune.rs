//! Rewriting the box without the reports a predicate rejects.

use super::{read, Entry};
use crate::util::display_safe;
use std::path::Path;

/// Drop the reports `keep` rejects and rewrite the box in one atomic step.
///
/// `Ok((kept, dropped))` counts reports, not bytes. The rewrite goes through
/// [`crate::util::atomic_write`], so a crash leaves either the old box or the
/// new one — never a truncated file — and the file keeps its mode. Every kept
/// report is written back with [`Entry::to_json_line`], which is exactly what
/// `append` wrote, so a line mx produced survives byte for byte.
///
/// A missing or unreadable file is `(0, 0)`, not an error: pruning a box that
/// was never written is a no-op, and there is no report to name. When nothing
/// would be dropped the file is left alone rather than rewritten with the same
/// bytes.
pub(crate) fn prune<F: Fn(&Entry) -> bool>(path: &Path, keep: F) -> Result<(usize, usize), String> {
    // The read-filter-rewrite is one transaction. Unlocked, a report appended
    // between the read and the rename was acknowledged to its agent and then
    // silently dropped, because the rewrite writes back only what it read.
    super::with_box_lock(path, || {
        let entries = read(path);
        let kept: Vec<&Entry> = entries.iter().filter(|entry| keep(entry)).collect();
        let dropped = entries.len() - kept.len();
        if dropped == 0 {
            return Ok((kept.len(), 0));
        }
        let mut text = String::new();
        for entry in &kept {
            text.push_str(&entry.to_json_line());
            text.push('\n');
        }
        crate::util::atomic_write(path, &text).map_err(|e| {
            format!(
                "cannot rewrite {}: {}",
                display_safe(&path.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        Ok((kept.len(), dropped))
    })
}
