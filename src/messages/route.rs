//! Parsing one queued line and the once-per-path warning cache.

use crate::registry;
use std::path::Path;

/// Warn about one (path, cause) at most once per process until the 256-entry
/// cache resets: the dashboard drains on every refresh, and a permanent
/// condition must not spam the log. Past `WARNED_MAX` distinct entries the set
/// clears, so a repeat warning can reappear (bounded, rare).
///
/// The cause is part of the key: the drain uses this for several distinct
/// conditions on the same queue path (a non-regular queue, a claim that will
/// not take, a requeue that will not publish), and keying on the path alone
/// silenced every one of them after the first, including the ones that mean
/// lines are stuck.
pub(crate) fn warn_once(path: &Path, cause: &'static str, message: &str) {
    use std::cell::RefCell;
    use std::collections::HashSet;
    thread_local! {
        static WARNED: RefCell<HashSet<(std::path::PathBuf, &'static str)>> =
            RefCell::new(HashSet::new());
    }
    // The dashboard drains on every refresh, so the set would otherwise grow
    // for the life of the process, one entry per path ever seen. Cap it and
    // start over: past the cap a repeat warning is a bounded, rare cost,
    // while the set stays O(1) in memory.
    const WARNED_MAX: usize = 256;
    let first = WARNED.with(|seen| {
        let mut seen = seen.borrow_mut();
        if seen.len() >= WARNED_MAX {
            seen.clear();
        }
        seen.insert((path.to_path_buf(), cause))
    });
    if first {
        crate::log::warning("messages", message);
    }
}

/// One queued line, parsed: the recipient and the text.
///
/// Only the two fields the drainer reads are kept, so a line costs the parse
/// plus two moved-out `String`s, and no full `Json` tree stays alive across
/// the delivery calls.
pub(crate) struct Routed {
    pub to: String,
    pub text: String,
}

/// `Routed` from one queued line, or `None` when it is malformed.
///
/// `parse` owns the whole line, so the two fields are moved out of the tree
/// instead of being copied and then dropped with it.
pub(crate) fn route(body: &str) -> Option<Routed> {
    let mut value = registry::Json::parse(body).ok()?;
    let fields = value.as_object_mut()?;
    let field = |fields: &mut Vec<(String, registry::Json)>, key: &str| {
        let index = fields.iter().position(|(k, _)| k == key)?;
        match &mut fields[index].1 {
            registry::Json::String(text) => Some(std::mem::take(text)),
            _ => None,
        }
    };
    let to = field(fields, "to")?;
    let text = field(fields, "text")?;
    Some(Routed { to, text })
}
