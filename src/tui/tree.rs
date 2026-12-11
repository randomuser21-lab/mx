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
pub(crate) struct TreeIndex {
    /// Parent's position in `workers`, or `None` for a root, an orphan whose
    /// parent is not in the list, and anything past the depth limit.
    parent: Vec<Option<u32>>,
    /// `false` when the worker has a later sibling, so its ancestor's guide
    /// column must continue.
    pub(crate) last_child: Vec<bool>,
    /// Fingerprint of the `(name, parent, objective)` sequence this index was
    /// built for (DB-07). Length alone cannot tell a rebuilt cache from one
    /// left behind by a same-length inline replacement in `actions.rs`, so
    /// validity is this fingerprint plus the length — recomputed over the
    /// current list, with no allocation.
    sig: u64,
}

/// FNV-1a offset basis: the fingerprint of an empty list, and `TreeIndex`'s
/// default signature so a default-constructed (empty) index validates
/// against an empty list.
const SIG_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const SIG_PRIME: u64 = 0x0000_0100_0000_01b3;

impl Default for TreeIndex {
    fn default() -> Self {
        TreeIndex {
            parent: Vec::new(),
            last_child: Vec::new(),
            sig: SIG_OFFSET,
        }
    }
}

fn mix_sig(sig: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *sig ^= u64::from(b);
        *sig = sig.wrapping_mul(SIG_PRIME);
    }
}

/// Fingerprint of everything the cache depends on: each worker's name,
/// parent and objective, in list order, length-prefixed per field so a
/// field boundary cannot be smuggled across workers.
fn tree_fingerprint(workers: &[Worker]) -> u64 {
    let mut sig = SIG_OFFSET;
    for w in workers {
        for field in [&*w.name, &*w.parent, &*w.objective] {
            mix_sig(&mut sig, &(field.len() as u64).to_le_bytes());
            mix_sig(&mut sig, field.as_bytes());
            mix_sig(&mut sig, &[0xff]);
        }
    }
    sig
}

impl TreeIndex {
    /// Whether this index was built for exactly `workers` (DB-07): same
    /// length *and* same fingerprint. A same-length replacement that
    /// changed a name, a parent or an objective therefore misses, even
    /// though the old length-only check passed and served stale guides
    /// and a stale objective count until the next refresh.
    pub(crate) fn is_valid_for(&self, workers: &[Worker]) -> bool {
        self.parent.len() == workers.len()
            && self.last_child.len() == workers.len()
            && self.sig == tree_fingerprint(workers)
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
    TreeIndex {
        sig: tree_fingerprint(workers),
        parent,
        last_child,
    }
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
/// tests, or replaced inline at the same length — DB-07).
pub(crate) fn objective_count(app: &App) -> usize {
    if app.tree.is_valid_for(&app.workers) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn test_worker(name: &str, parent: &str, objective: &str) -> Worker {
        Worker {
            incarnation: "".into(),
            name: name.into(),
            harness: "omp".into(),
            task: "task".into(),
            dir: std::path::PathBuf::from("/tmp/project").into(),
            session: format!("mx-{name}").into(),
            created: 0,
            updated: 0,
            status: "running".into(),
            orchestrator: "".into(),
            parent: parent.into(),
            depth: 0,
            socket: "".into(),
            mx_tools: None,
            model: "".into(),
            objective: objective.into(),
            health: crate::worker::Health::Unknown,
            last_output_secs: None,
            turn_failures: 0,
            turn_retry_at: None,
            idle: false,
        }
    }

    fn test_app(workers: Vec<Worker>) -> App {
        App {
            root: std::path::PathBuf::from("/tmp/project"),
            cfg: Config::default(),
            workers,
            selected: 0,
            screen: super::super::Screen::Browse,
            pane_activity: std::collections::HashMap::new(),
            toast: None,
            orchestrator: String::new(),
            quit: false,
            size: (100, 30),
            filter: super::super::Field::new(""),
            filtering: false,
            log: Vec::new(),
            log_scroll: 0,
            feed: std::collections::HashMap::new(),
            seen: std::collections::HashMap::new(),
            results: std::collections::HashMap::new(),
            input: false,
            tree: TreeIndex::default(),
            objective_count: 0,
        }
    }

    #[test]
    fn cached_index_is_valid_for_its_own_list_only() {
        let workers = vec![
            test_worker("root", "", "obj-a"),
            test_worker("child", "root", "obj-a"),
        ];
        let index = build_tree_index(&workers);
        assert!(index.is_valid_for(&workers));
        // A default index validates against an empty list and nothing else.
        assert!(TreeIndex::default().is_valid_for(&[]));
        assert!(!TreeIndex::default().is_valid_for(&workers));
    }

    #[test]
    fn same_length_replacement_is_detected_by_fingerprint() {
        // DB-07: replacing a list at the SAME length (an inline
        // `app.workers = …` in actions.rs) used to pass the length-only
        // validity check and serve stale guides/objective counts. Any
        // change to name, parent or objective must invalidate.
        let workers = vec![
            test_worker("root", "", "obj-a"),
            test_worker("child", "root", "obj-a"),
        ];
        let index = build_tree_index(&workers);

        let mut reparented = workers.clone();
        reparented[1].parent = "".into();
        assert!(!index.is_valid_for(&reparented), "parent change must miss");

        let mut reobjective = workers.clone();
        reobjective[1].objective = "obj-b".into();
        assert!(!index.is_valid_for(&reobjective), "objective change must miss");

        let mut renamed = workers.clone();
        renamed[1].name = "other".into();
        assert!(!index.is_valid_for(&renamed), "name change must miss");

        // Length still matters on its own.
        let mut shorter = workers.clone();
        shorter.pop();
        assert!(!index.is_valid_for(&shorter));
    }

    #[test]
    fn objective_count_recomputes_after_same_length_replacement() {
        let mut app = test_app(vec![
            test_worker("a", "", "obj-a"),
            test_worker("b", "a", "obj-a"),
        ]);
        rebuild_tree_cache(&mut app);
        assert_eq!(objective_count(&app), 1);
        // Inline replacement, same length, no rebuild: the cached figure
        // would be stale, so the count is recomputed.
        app.workers[1].objective = "obj-b".into();
        assert_eq!(objective_count(&app), 2);
    }
}
