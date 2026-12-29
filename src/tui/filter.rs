//! The live list filter: matching, the shown-set, and moving the selection
//! over it. State lives in `super`; rendering in `paint`.

use super::App;
use crate::registry::Worker;

/// Case-insensitive substring test with no allocation: a windowed search that
/// ASCII-case-folds each candidate slice with `eq_ignore_ascii_case`. `needle`
/// must be non-empty and already case-folded. Only valid for ASCII fields
/// (name, harness, status); the free-text `task` needs Unicode folding.
pub(crate) fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    h.len() >= n.len() && (0..=h.len() - n.len()).any(|i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

/// Case-insensitive substring test over the fields a user would search by:
/// name, harness, status (the word the row shows) and task text. `needle` is
/// already case-folded once by the caller. The first three are ASCII, so they
/// use the allocation-free windowed search; `task` is free text and needs full Unicode folding, so it
/// pays one `to_lowercase()` per worker — only on the filtered path, never on
/// the unfiltered 1000-worker one.
pub(crate) fn matches_filter(worker: &Worker, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    [&*worker.name, &*worker.harness, worker.status_label()]
        .iter()
        .any(|field| contains_ignore_ascii_case(field, needle))
        || worker.task.to_lowercase().contains(needle)
}

/// Indices of the workers passing the filter, in list order. `None` when no
/// filter is active, so the common path allocates nothing.
pub(crate) fn shown_indices(app: &App) -> Option<Vec<usize>> {
    if app.filter.text.is_empty() {
        return None;
    }
    // Case-fold the needle once here; `matches_filter` then only folds the
    // free-text `task` field per worker (Unicode-aware) on this filtered path.
    let needle = app.filter.text.to_lowercase();
    Some(
        app.workers
            .iter()
            .enumerate()
            .filter(|(_, w)| matches_filter(w, &needle))
            .map(|(i, _)| i)
            .collect(),
    )
}

/// Keep `selected` on the same record while it stays visible; once it does
/// not, snap to the nearest visible worker after it, then before it. An
/// empty visible set leaves `selected` alone, on a hidden worker: a key that
/// acts on one goes through [`selected_worker`].
pub(crate) fn snap_into(selected: &mut usize, workers_len: usize, shown: &[usize]) {
    if shown.is_empty() {
        *selected = (*selected).min(workers_len.saturating_sub(1));
        return;
    }
    if shown.contains(selected) {
        return;
    }
    *selected = shown
        .iter()
        .find(|&&i| i > *selected)
        .or_else(|| shown.iter().rev().find(|&&i| i < *selected))
        .copied()
        .unwrap_or(*selected);
}

/// The worker under the highlight, `None` when the filter hides every worker.
/// `selected` alone still names one of them then.
pub(crate) fn selected_worker(app: &App) -> Option<&Worker> {
    let needle = app.filter.text.to_lowercase();
    app.workers
        .get(app.selected)
        .filter(|worker| matches_filter(worker, &needle))
}

/// Snap the selection onto the shown set, computing it from `app`.
pub(crate) fn snap_selection(app: &mut App) {
    let next = if let Some(shown) = shown_indices(app) {
        let len = app.workers.len();
        let mut selected = app.selected;
        snap_into(&mut selected, len, &shown);
        selected
    } else {
        app.selected.min(app.workers.len().saturating_sub(1))
    };
    set_selected(app, next);
}

/// Point the dashboard at another worker. Every navigation path goes through
/// here so the selection moves in one place.
pub(crate) fn set_selected(app: &mut App, index: usize) {
    app.selected = index;
}

/// Move the selection to the next (or previous) *shown* worker. Direction is
/// ±1. Without a filter this is the plain list walk.
pub(crate) fn move_selection(app: &mut App, dir: i32) {
    if app.workers.is_empty() {
        return;
    }
    let Some(shown) = shown_indices(app) else {
        let next = if dir > 0 {
            (app.selected + 1).min(app.workers.len() - 1)
        } else {
            app.selected.saturating_sub(1)
        };
        set_selected(app, next);
        return;
    };
    if shown.is_empty() {
        return;
    }
    let pos = shown
        .iter()
        .position(|&i| i == app.selected)
        .map_or(0, |p| p as i32 + dir)
        .clamp(0, shown.len() as i32 - 1) as usize;
    set_selected(app, shown[pos]);
}

/// Jump to the first or last shown worker.
pub(crate) fn jump_selection(app: &mut App, last: bool) {
    if app.workers.is_empty() {
        return;
    }
    let Some(shown) = shown_indices(app) else {
        let next = if last { app.workers.len() - 1 } else { 0 };
        set_selected(app, next);
        return;
    };
    if shown.is_empty() {
        return;
    }
    let next = if last {
        *shown.last().unwrap()
    } else {
        shown[0]
    };
    set_selected(app, next);
}
