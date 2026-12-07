//! The worker tree: ancestry, sibling guides and the per-generation cache the
//! painters read. The rows are built in one O(n) pass and memoized on refresh.

use super::{App, snap_selection};
use crate::registry::Worker;
use std::collections::{HashMap, HashSet};

/// For each worker, the ancestor chain, whether it is the last child at each
/// level, and whether it is the last child of its own parent.
pub(crate) struct TreeRow {
    pub(crate) depth: usize,
    /// One bool per ancestor level: true when that ancestor still has a
    /// sibling after it, so its guide column must continue.
    pub(crate) guides: Vec<bool>,
    pub(crate) is_last: bool,
}

/// Build the name→position index and the sibling `is_last` flags for a worker
/// list in one O(n) pass. Shared by the refresh-time cache rebuild and the
/// compose-time fallback for a list that has not been through a refresh.
pub(crate) fn build_tree_index(workers: &[Worker]) -> (HashMap<String, usize>, Vec<bool>) {
    let mut index: HashMap<String, usize> = HashMap::with_capacity(workers.len());
    for (i, w) in workers.iter().enumerate() {
        index.insert(w.name.to_string(), i);
    }
    // `is_last` is about siblings, and the registry keeps children right after
    // their parent, so the last worker seen for a parent is the last child.
    let mut last_child = vec![true; workers.len()];
    let mut seen: HashSet<&str> = HashSet::new();
    for i in (0..workers.len()).rev() {
        let parent = &*workers[i].parent;
        if parent.is_empty() {
            continue;
        }
        if !seen.insert(parent) {
            last_child[i] = false;
        }
    }
    (index, last_child)
}

/// Recompute the per-generation tree cache after `app.workers` changes. Called
/// from the refresh drain, never from `compose`.
pub(crate) fn rebuild_tree_cache(app: &mut App) {
    let (index, last_child) = build_tree_index(&app.workers);
    app.objective_count = app
        .workers
        .iter()
        .map(|w| &*w.objective)
        .filter(|name| !name.is_empty())
        .collect::<HashSet<_>>()
        .len();
    app.tree_index = index;
    app.tree_last_child = last_child;
    // The list has changed generation (refresh drain, bootstrap): with a
    // filter applied the stored index can now name a hidden worker, leaving
    // no highlight on screen. Keep the selection on a visible row.
    snap_selection(app);
}

/// Distinct non-empty objective count: the cached figure when it matches the
/// current list, recomputed otherwise (a list set without a refresh, as in
/// tests).
pub(crate) fn objective_count(app: &App) -> usize {
    if app.tree_last_child.len() == app.workers.len() {
        app.objective_count
    } else {
        app.workers
            .iter()
            .map(|w| &*w.objective)
            .filter(|name| !name.is_empty())
            .collect::<HashSet<_>>()
            .len()
    }
}

/// Build a `TreeRow` for each index in `indices`, walking `index` for ancestry
/// and `last_child` for sibling guides. The single row builder shared by the
/// cached full-list path (`paint`) and the filtered shown-set path; only the
/// index and the index iterator differ. `K` is the index key type — `String`
/// for the cached list, `&str` for the filtered set rebuilt each compose.
pub(crate) fn tree_rows<K, I>(
    workers: &[Worker],
    index: &HashMap<K, usize>,
    last_child: &[bool],
    indices: I,
) -> Vec<TreeRow>
where
    K: std::borrow::Borrow<str> + std::hash::Hash + Eq,
    I: Iterator<Item = usize>,
{
    indices
        .map(|i| {
            let worker = &workers[i];
            let mut chain: Vec<usize> = Vec::new();
            let mut current = worker;
            let mut guard = 0;
            // The chain ends at the first ancestor missing from `index`, which
            // makes the row root-level (a hidden parent in the filtered view).
            while !current.parent.is_empty() && guard < 32 {
                let Some(&parent) = index.get(&*current.parent) else {
                    break;
                };
                chain.push(parent);
                current = &workers[parent];
                guard += 1;
            }
            chain.reverse();
            let guides = chain.iter().map(|&idx| !last_child[idx]).collect();
            TreeRow {
                depth: chain.len(),
                guides,
                is_last: last_child[i],
            }
        })
        .collect()
}

/// Ancestry over the shown rows only. Design choice: a filtered row whose
/// parent is hidden becomes a root-level row — keeping the parent chain
/// visible would fight the filter, and a broken guide column reads worse
/// than a shallower tree.
pub(crate) fn tree_rows_filtered(
    workers: &[Worker],
    shown: &[usize],
    start: usize,
    end: usize,
) -> Vec<TreeRow> {
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(shown.len());
    for &i in shown {
        index.insert(&*workers[i].name, i);
    }
    let mut last_child = vec![true; workers.len()];
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for &i in shown.iter().rev() {
        let parent = &*workers[i].parent;
        if parent.is_empty() {
            continue;
        }
        if seen.insert(parent, i).is_some() {
            last_child[i] = false;
        }
    }
    // Only the visible window `[start, end)` of the shown set needs a row.
    tree_rows(
        workers,
        &index,
        &last_child,
        shown[start..end].iter().copied(),
    )
}
