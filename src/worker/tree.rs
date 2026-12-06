use crate::registry::Worker;
use std::path::Path;

/// name → parent for the whole registry, built once per subtree query.
///
/// The walk below needs the parent of any name it lands on; a `find` per hop
/// made that O(n) each, so a subtree query was O(n²·depth). One pass into a map
/// makes each hop O(1). `or_insert` keeps the first record on a duplicate name,
/// matching the `find`-first behaviour the walk had.
pub(crate) fn parent_map(all: &[Worker]) -> std::collections::HashMap<&str, &str> {
    let mut map = std::collections::HashMap::with_capacity(all.len());
    for w in all {
        map.entry(&*w.name).or_insert(&*w.parent);
    }
    map
}

/// True when `name` sits in the subtree of `ancestor` at most `depth` parent
/// hops below it, over a prebuilt [`parent_map`]. Walks upward so a cycle can
/// only cost `depth` steps.
pub(crate) fn within_mapped(
    map: &std::collections::HashMap<&str, &str>,
    ancestor: &str,
    name: &str,
    depth: u64,
) -> bool {
    let mut current = name;
    for _ in 0..depth {
        let Some(&parent) = map.get(current) else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        if parent.is_empty() {
            return false;
        }
        current = parent;
    }
    false
}
/// The workers below `ancestor`, at most `depth` parent hops down.
///
/// depth 1 is the direct children. A larger value reaches a subtree, which is
/// what lets a team leader address its squad with one broadcast. Both the MCP
/// `message_children` tool and `mx worker children --depth` read this, so the
/// two surfaces cannot disagree about who is in the subtree.
pub fn subtree(root: &Path, ancestor: &str, depth: u64) -> Result<Vec<Worker>, String> {
    let all = crate::registry::list(root)?;
    subtree_from(&all, ancestor, depth)
}

/// [`subtree`] over a registry listing the caller already parsed, so a command
/// that needs the records itself does not make the walk re-read the store.
pub fn subtree_from(all: &[Worker], ancestor: &str, depth: u64) -> Result<Vec<Worker>, String> {
    if ancestor.trim().is_empty() || depth == 0 {
        return Ok(Vec::new());
    }
    // The direct-children case is answered exactly, without a walk: a record
    // whose parent link points back into itself must still appear once.
    if depth == 1 {
        return Ok(all
            .iter()
            .filter(|w| &*w.parent == ancestor)
            .cloned()
            .collect());
    }
    let map = parent_map(all);
    Ok(all
        .iter()
        .filter(|w| within_mapped(&map, ancestor, &w.name, depth))
        .cloned()
        .collect())
}

/// [`subtree_from`] reduced to names: the same walk, no `Worker` clones.
///
/// `readable_workers_from` builds a set of names, so cloning every record in
/// the subtree just to map it back to a name was waste on every channel read.
pub fn subtree_names_from(
    all: &[Worker],
    ancestor: &str,
    depth: u64,
) -> Result<Vec<String>, String> {
    if ancestor.trim().is_empty() || depth == 0 {
        return Ok(Vec::new());
    }
    if depth == 1 {
        return Ok(all
            .iter()
            .filter(|w| &*w.parent == ancestor)
            .map(|w| w.name.to_string())
            .collect());
    }
    let map = parent_map(all);
    Ok(all
        .iter()
        .filter(|w| within_mapped(&map, ancestor, &w.name, depth))
        .map(|w| w.name.to_string())
        .collect())
}
pub fn descendants_from(all: &[Worker], name: &str) -> Vec<Worker> {
    fn walk(
        all: &[Worker],
        parent: &str,
        seen: &mut std::collections::HashSet<String>,
        out: &mut Vec<Worker>,
    ) {
        for worker in all.iter().filter(|w| &*w.parent == parent) {
            if !seen.insert(worker.name.to_string()) {
                continue;
            }
            walk(all, &worker.name, seen, out);
            out.push(worker.clone());
        }
    }
    let mut seen = std::collections::HashSet::new();
    // Seed the target so a hand-edited parent cycle cannot add it twice.
    seen.insert(name.to_string());
    let mut found = Vec::new();
    walk(all, name, &mut seen, &mut found);
    found
}
