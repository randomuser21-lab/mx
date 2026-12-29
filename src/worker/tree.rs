use crate::registry::Worker;

/// Whether `w` is a direct child of the worker now called `parent`.
///
/// The link is a name, and a name can be reused: a `lead` spawned after the
/// first one was forgotten must not inherit the children the first one left
/// behind, or closing it would close them. A child is always created after its
/// parent, and a restart keeps `created`, so an older record belongs to an
/// earlier holder of the name. A `parent` without a record is matched by name.
pub(crate) fn is_child(all: &[Worker], w: &Worker, parent: &str) -> bool {
    &*w.parent == parent && born_after(created_of(all, parent), w)
}

fn created_of(all: &[Worker], name: &str) -> Option<u64> {
    all.iter().find(|w| &*w.name == name).map(|w| w.created)
}

fn born_after(parent_created: Option<u64>, w: &Worker) -> bool {
    parent_created.is_none_or(|created| w.created >= created)
}

/// Whether `name` is strictly below `ancestor`, a worker with a record. In a
/// hand-edited parent cycle nobody is below anybody.
pub(crate) fn is_descendant(all: &[Worker], ancestor: &str, name: &str) -> bool {
    let map = parent_map(all);
    let depth = all.len() as u64;
    map.contains_key(ancestor)
        && within_mapped(&map, ancestor, name, depth)
        && !within_mapped(&map, name, ancestor, depth)
}

/// name → parent for the whole registry, built once per subtree query.
///
/// The walk below needs the parent of any name it lands on; a `find` per hop
/// made that O(n) each, so a subtree query was O(n²·depth). One pass into a map
/// makes each hop O(1). `or_insert` keeps the first record on a duplicate name,
/// matching the `find`-first behaviour the walk had. A link to an earlier
/// holder of the parent's name reads as no parent (see [`is_child`]).
pub(crate) fn parent_map(all: &[Worker]) -> std::collections::HashMap<&str, &str> {
    let mut created = std::collections::HashMap::with_capacity(all.len());
    for w in all {
        created.entry(&*w.name).or_insert(w.created);
    }
    let mut map = std::collections::HashMap::with_capacity(all.len());
    for w in all {
        let own = born_after(created.get(&*w.parent).copied(), w);
        map.entry(&*w.name)
            .or_insert(if own { &*w.parent } else { "" });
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
/// The workers below `ancestor`, at most `depth` parent hops down, over a
/// registry listing the caller already parsed, so a command that needs the
/// records itself does not make the walk re-read the store.
pub(crate) fn subtree_from(all: &[Worker], ancestor: &str, depth: u64) -> Vec<Worker> {
    if ancestor.trim().is_empty() || depth == 0 {
        return Vec::new();
    }
    // The direct-children case is answered exactly, without a walk: a record
    // whose parent link points back into itself must still appear once.
    if depth == 1 {
        return all
            .iter()
            .filter(|w| is_child(all, w, ancestor))
            .cloned()
            .collect();
    }
    let map = parent_map(all);
    all.iter()
        .filter(|w| within_mapped(&map, ancestor, &w.name, depth))
        .cloned()
        .collect()
}

/// [`subtree_from`] reduced to names: the same walk, no `Worker` clones.
///
/// `readable_workers_from` builds a set of names, so cloning every record in
/// the subtree just to map it back to a name was waste on every channel read.
pub(crate) fn subtree_names_from(all: &[Worker], ancestor: &str, depth: u64) -> Vec<String> {
    if ancestor.trim().is_empty() || depth == 0 {
        return Vec::new();
    }
    if depth == 1 {
        return all
            .iter()
            .filter(|w| is_child(all, w, ancestor))
            .map(|w| w.name.to_string())
            .collect();
    }
    let map = parent_map(all);
    all.iter()
        .filter(|w| within_mapped(&map, ancestor, &w.name, depth))
        .map(|w| w.name.to_string())
        .collect()
}
pub(crate) fn descendants_from(all: &[Worker], name: &str) -> Vec<Worker> {
    fn walk(
        all: &[Worker],
        parent: &str,
        seen: &mut std::collections::HashSet<String>,
        out: &mut Vec<Worker>,
    ) {
        let created = created_of(all, parent);
        for worker in all
            .iter()
            .filter(|w| &*w.parent == parent && born_after(created, w))
        {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::sample;

    fn worker(name: &str, parent: &str, created: u64) -> Worker {
        let mut w = sample(name, 1);
        w.parent = parent.into();
        w.created = created;
        w
    }

    /// A second `lead` is not the parent of what the first one left behind.
    #[test]
    fn a_reused_name_does_not_adopt_the_children_of_its_namesake() {
        let all = [
            worker("lead", "", 50),
            worker("stale", "lead", 20),
            worker("below-stale", "stale", 60),
            worker("kid", "lead", 50),
            worker("grandkid", "kid", 70),
        ];
        let names: Vec<String> = descendants_from(&all, "lead")
            .iter()
            .map(|w| w.name.to_string())
            .collect();
        assert_eq!(names, ["grandkid", "kid"]);
        assert_eq!(subtree_names_from(&all, "lead", 1), ["kid"]);
        assert_eq!(subtree_names_from(&all, "lead", 9), ["kid", "grandkid"]);
        assert!(is_descendant(&all, "lead", "grandkid"));
        assert!(!is_descendant(&all, "lead", "below-stale"));
    }
}
