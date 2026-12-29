//! Appending one report to the global box.

use super::{Entry, MAX_BYTES};
use crate::util::{display_safe, ensure_dir};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

/// Append one report. A malformed path is reported so an agent learns that its
/// feedback did not land instead of believing it was heard.
pub(crate) fn append(path: &Path, entry: &Entry) -> Result<(), String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    ensure_dir(dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    // Rotation and the append are one critical section: without the lock a
    // concurrent appender keeps writing to the inode that just became `.1`,
    // and `read` never looks there again.
    super::with_box_lock(path, || {
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.len() >= MAX_BYTES {
                let rotated = path.with_extension("jsonl.1");
                let _ = std::fs::remove_file(&rotated);
                let _ = std::fs::rename(path, &rotated);
            }
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| {
                format!(
                    "cannot open {}: {}",
                    display_safe(&path.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })?;
        file.write_all(format!("{}\n", entry.to_json_line()).as_bytes())
            .map_err(|e| {
                format!(
                    "cannot write {}: {}",
                    display_safe(&path.display().to_string(), false),
                    display_safe(&e.to_string(), false)
                )
            })
    })
}
