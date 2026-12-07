//! The worker tree: ancestry, sibling guides and the per-generation cache the
//! painters read. The rows are built in one O(n) pass and memoized on refresh.

use super::{App, snap_selection};
use crate::registry::Worker;
use std::collections::HashSet;

/// Where each worker's parent sits, plus the sibling `is_last` flags.
///
/// The ancestor of a row is an index, so the tree walk is an array read per
/// level. It used to be a `HashMap<String, usize>` keyed by the parent's name:
/// that held a fresh `String` per worker for the life of the list and hashed
/// the parent name once per ancestor per visible row, on every frame. One
/// `u32` per worker answers both, and the name map that builds it is a
/// scratch dropped before the cache is stored.
#[derive(Default)]
pub(crate) struct TreeIndex {
    /// Parent's position in `workers`, or `None` for a root, an orphan whose
    /// parent is not in the list, and anything past the depth limit.
    parent: Vec<Option<u32>>,
    /// `false` when the worker has a later sibling, so its ancestor's guide
    /// column must continue.
    pub(crate) last_child: Vec<bool>,
}

impl TreeIndex {
    pub(crate) fn len(&self) -> usize {
        self.last_child.len()
    }

    fn parent_of(&self, worker: usize) -> Option<usize> {
        self.parent
            .get(worker)
            .copied()
            .flatten()
            .map(|at| at as usize)
    }

    fn last_child_of(&self, worker: usize) -> bool {
        self.last_child.get(worker).copied().unwrap_or(true)
    }
}

/// Deepest ancestor chain a row draws a guide for. The walk stops here, so a
/// cycle cannot ask for more columns than this.
pub(crate) const MAX_TREE_DEPTH: usize = 32;

/// For each worker, the ancestor chain, whether it is the last child at each
/// level, and whether it is the last child of its own parent.
///
/// `guides` is inline rather than a `Vec<bool>`: the painters build one
/// `TreeRow` per visible row on every frame, and a heap vector each was one
/// allocation per row per frame. Only `guides[..depth]` is meaningful.
pub(crate) struct TreeRow {
    pub(crate) depth: usize,
    pub(crate) guides: [bool; MAX_TREE_DEPTH],
    pub(crate) is_last: bool,
}

/// Build the parent index and the sibling `is_last` flags for a worker list in
/// one O(n) pass. Shared by the refresh-time cache rebuild and the
/// compose-time fallback for a list that has not been through a refresh.
pub(crate) fn build_tree_index(workers: &[Worker]) -> TreeIndex {
    // The name map is scratch: it exists to turn a parent *name* into an index
    // and is dropped as soon as every worker has one. Retaining it (as a
    // `HashMap<String, usize>`) was the reason every worker also kept a second
    // allocation of its own name.
    let mut at: std::collections::HashMap<&str, usize> = std::collections::HashMap::with_capacity(
        workers.len(),
    );
    for (i, w) in workers.iter().enumerate() {
        at.insert(&w.name, i);
    }
    let mut parent = Vec::with_capacity(workers.len());
    for w in workers {
        parent.push(if w.parent.is_empty() {
            None
        } else {
            at.get(&*w.parent).map(|&p| p as u32)
        });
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
    TreeIndex { parent, last_child }
}

/// Recompute the per-generation tree cache after `app.workers` changes. Called
/// from the refresh drain, never from `compose`.
pub(crate) fn rebuild_tree_cache(app: &mut App) {
    app.objective_count = app
        .workers
        .iter()
        .map(|w| &*w.objective)
        .filter(|name| !name.is_empty())
        .collect::<HashSet<_>>()
        .len();
    app.tree = build_tree_index(&app.workers);
    // The list has changed generation (refresh drain, bootstrap): with a
    // filter applied the stored index can now name a hidden worker, leaving
    // no highlight on screen. Keep the selection on a visible row.
    snap_selection(app);
}

/// Distinct non-empty objective count: the cached figure when it matches the
/// current list, recomputed otherwise (a list set without a refresh, as in
/// tests).
pub(crate) fn objective_count(app: &App) -> usize {
    if app.tree.len() == app.workers.len() {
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

/// Build a `TreeRow` for each index in `indices`, walking `parent_of` for
/// ancestry and `last_child_of` for sibling guides. The single row builder
/// shared by the cached list path and the filtered shown-set path; only the
/// lookups behind the two closures differ.
fn tree_rows_by<F, G, I>(
    parent_of: F,
    last_child_of: G,
    indices: I,
) -> Vec<TreeRow>
where
    F: Fn(usize) -> Option<usize>,
    G: Fn(usize) -> bool,
    I: Iterator<Item = usize>,
{
    indices
        .map(|i| {
            let mut chain: Vec<usize> = Vec::new();
            let mut current = i;
            // The chain ends at the first ancestor the index does not know,
            // which makes the row root-level (a hidden parent in the filtered
            // view). The guard keeps a cycle from looping forever.
            while let Some(parent) = parent_of(current) {
                if chain.len() >= MAX_TREE_DEPTH {
                    break;
                }
                chain.push(parent);
                current = parent;
            }
            chain.reverse();
            let mut guides = [false; MAX_TREE_DEPTH];
            for (slot, &ancestor) in guides.iter_mut().zip(chain.iter()) {
                *slot = !last_child_of(ancestor);
            }
            TreeRow {
                depth: chain.len(),
                guides,
                is_last: last_child_of(i),
            }
        })
        .collect()
}

/// Rows for a contiguous window of the cached full-list order.
pub(crate) fn tree_rows<I>(index: &TreeIndex, indices: I) -> Vec<TreeRow>
where
    I: Iterator<Item = usize>,
{
    tree_rows_by(
        |i| index.parent_of(i),
        |i| index.last_child_of(i),
        indices,
    )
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
    let mut index: std::collections::HashMap<&str, usize> = std::collections::HashMap::with_capacity(
        shown.len(),
    );
    for &i in shown {
        index.insert(&*workers[i].name, i);
    }
    let mut last_child = vec![true; workers.len()];
    let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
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
    tree_rows_by(
        |i| {
            let parent = &*workers[i].parent;
            if parent.is_empty() {
                return None;
            }
            index.get(parent).copied()
        },
        |i| last_child.get(i).copied().unwrap_or(true),
        shown[start..end].iter().copied(),
    )
}
