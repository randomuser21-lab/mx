//! Small state transitions over `App`: the screen id the loop diffs on, and the
//! per-worker unread-feed bookkeeping. Rendering and key handling live elsewhere.

use super::{App, Screen};
use std::collections::HashSet;

pub(crate) fn screen_id(app: &App) -> u8 {
    match app.screen {
        Screen::Browse => {
            // The filter prompt is an overlay too: the loop must clear once
            // when it opens or closes, but typing inside it only changes the
            // bar row, which the frame diff already handles. An applied
            // filter also reflows the list, so it gets its own id.
            if app.filtering {
                6
            } else if !app.filter.text.is_empty() {
                7
            } else {
                0
            }
        }
        Screen::New(_) => 1,
        Screen::ConfirmKill(_) => 2,
        Screen::ConfirmDelete(_) => 3,
        Screen::ConfirmRestart(_) => 4,
        // The help overlay owns the screen, but its scroll position must not
        // change the id: page-down is a repaint of the same overlay, and a
        // changing id would clear the whole screen on every press.
        Screen::Help { .. } => 5,
        // The log overlay owns the screen like the help box, so the loop has
        // to clear on open and on close instead of diffing across both.
        Screen::Log => 8,
    }
}

/// Unread lines for one worker: what its channels hold beyond the figure the
/// dashboard has already shown. Zero when nothing arrived since the last look.
pub(crate) fn unread_for(app: &App, name: &str) -> u64 {
    let feed = app.feed.get(name).copied().unwrap_or(0);
    let seen = app.seen.get(name).copied().unwrap_or(0);
    feed.saturating_sub(seen)
}

/// Absorb one refresh pass.
///
/// A worker starts at zero read lines, not at its current count: the dashboard
/// has displayed nothing yet, so everything its channels hold is unread — that
/// is the point of the badge, since an orchestrator opens the dashboard to find
/// out which child spoke while it was away. A worker that vanished from the
/// registry loses its figures instead of leaving them behind forever.
pub(crate) fn absorb_feed(app: &mut App, feed: &[crate::feed::Feed]) {
    // The map is updated in place: a pass over an unchanged registry keeps the
    // name allocations it already holds, where rebuilding it cloned a name per
    // worker every two seconds. The key sets are equal exactly when the lengths
    // match and every arriving name is already known, which is the case that
    // costs nothing to check; only a registry that gained or lost a record pays
    // the sweep.
    let unchanged = app.feed.len() == feed.len()
        && feed.iter().all(|entry| app.feed.contains_key(&*entry.name));
    if !unchanged {
        let live: HashSet<&str> = feed.iter().map(|entry| &*entry.name).collect();
        app.feed.retain(|name, _| live.contains(name.as_str()));
        app.seen.retain(|name, _| live.contains(name.as_str()));
    }
    for entry in feed {
        match app.feed.get_mut(&*entry.name) {
            Some(lines) => {
                // The count only shrinks when a channel rotated, and the append
                // that rotated it is unread. Keep what was unread before, or the
                // badge stays at zero until the new file outgrows the old one.
                if entry.lines < *lines {
                    if let Some(seen) = app.seen.get_mut(&*entry.name) {
                        let unread = lines.saturating_sub(*seen).max(1);
                        *seen = entry.lines.saturating_sub(unread);
                    }
                }
                *lines = entry.lines;
            }
            None => {
                app.feed.insert(entry.name.to_string(), entry.lines);
            }
        }
    }
}

/// This worker has been viewed: everything it has written so far is now read,
/// so its badge clears, the way an opened inbox stops being unread.
pub(crate) fn mark_viewed(app: &mut App, name: &str) {
    if let Some(lines) = app.feed.get(name).copied() {
        app.seen.insert(name.to_string(), lines);
    }
}
