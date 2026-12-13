//! Releasing a token and the `--ttl` holder park.

use crate::util::display_safe;
use std::fs;
use std::path::Path;
use std::time::Duration;

use super::tickets::{held_path, lock_dir, pid_alive};
use super::Token;

/// Release a token. Idempotent: a second release is not an error, because a
/// retry or a `Drop` after an explicit release is normal.
///
/// Only the kernel can hand a live slot back (closing the holder's descriptor
/// is the unlock), so this clears the bookkeeping of a holder that is gone: its
/// queue entry and its presentation file. A token whose owner is still running
/// is refused, because deleting `held-<slot>` would make a lock that is still
/// held read as free.
pub(crate) fn release(root: &Path, name: &str, id: &str) -> Result<(), String> {
    let dir = lock_dir(root, name)?;
    let Some((slot, pid, seq)) = Token::parse_id(id) else {
        return Err(format!("invalid token `{}`", display_safe(id, false)));
    };
    if seq == 0 {
        return Err(format!(
            "token `{}` is a nested acquisition (seq 0): it shares its outer guard's descriptor and has nothing of its own to release",
            display_safe(id, false)
        ));
    }
    if pid != std::process::id() && pid_alive(pid) {
        return Err(format!(
            "token `{}` is held by pid {}, which is still running; only the holder releases it",
            display_safe(id, false),
            pid
        ));
    }
    let _ = fs::remove_file(dir.join(format!("ticket-{seq}-{pid}")));
    let _ = fs::remove_file(held_path(&dir, slot));
    println!("released {} (slot {})", display_safe(id, false), slot);
    Ok(())
}

/// Park the current thread until `ttl` passes, then drop the token. This is
/// the holder side of `--ttl`: nothing can hand the slot to a second process
/// while this one is still inside the critical section, so the holder is the
/// only one that may decide it has held it long enough.
pub(crate) fn hold(token: Token, ttl: Duration) {
    std::thread::sleep(ttl);
    drop(token);
}
