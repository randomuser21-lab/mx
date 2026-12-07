//! Reading every parseable report back out of the global box.

use super::Entry;
use std::path::Path;

/// Every parseable report in the file, oldest first. A half-written or hand-
/// edited line is skipped rather than hiding the reports around it.
pub(crate) fn read(path: &Path) -> Vec<Entry> {
    // Bytes, not `read_to_string`: the box is append-only, up to 4 MiB, and
    // hand-editable, so one invalid byte must not hide every report (and make
    // `prune` answer `(0, 0)` with nothing to clean).
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(Entry::from_json_line)
        .collect()
}
