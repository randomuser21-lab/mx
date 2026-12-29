use super::record::Worker;
use std::collections::HashMap;

/// Workers ordered depth-first, so the dashboard can render a tree.
///
/// Children are bucketed under their parent in one pass and the walk is
/// iterative, so the cost is linear in the registry size instead of a scan per
/// parent. A record whose `parent` names nobody is emitted at the root, which
/// keeps orphans and older-version records visible.
///
/// RG-04: roots and siblings are emitted in a defined order —
/// `(created, name, session)`, ties by input index — never in the order
/// the directory enumeration happened to return files. The listing pass
/// feeds this walk records in scan order, so without the sort the same
/// registry could render roots in a different sequence after every pass
/// that parsed a changed record.
pub(crate) fn tree_order(workers: &[Worker]) -> Vec<(usize, usize)> {
    // Bucket 0 is the walk order: roots first, then every record, so an orphan
    // that hangs off a missing parent still shows up at the root. Every other
    // bucket is the child list of one worker name, in ascending index order.
    //
    // Counting sort into one flat buffer instead of a `Vec<Vec<usize>>` (a heap
    // allocation per distinct parent): two linear passes and O(n) space, so a
    // deep tree no longer costs hundreds of small allocations per refresh. The
    // emitted order is byte-for-byte what the per-parent-Vec walk produced.
    let n = workers.len();
    let mut by_parent: HashMap<&str, usize> = HashMap::new();
    // counts[b] = number of slots in bucket b; bucket ids start at 1 for parents.
    let mut counts: Vec<usize> = vec![0];
    let mut roots = 0usize;
    for worker in workers {
        if worker.parent.is_empty() {
            roots += 1;
            continue;
        }
        let bucket = if let Some(&bucket) = by_parent.get(&*worker.parent) {
            bucket
        } else {
            let bucket = counts.len();
            counts.push(0);
            by_parent.insert(&*worker.parent, bucket);
            bucket
        };
        counts[bucket] += 1;
    }
    // Bucket 0 holds the roots followed by every record.
    counts[0] = roots + n;

    // name_bucket[i] = bucket to descend into for worker i's own name, or 0
    // (the root bucket, never a real parent) when nobody lists it as a parent.
    let mut name_bucket = vec![0usize; n];
    for (i, worker) in workers.iter().enumerate() {
        name_bucket[i] = by_parent.get(&*worker.name).copied().unwrap_or(0);
    }

    // Prefix sums give each bucket its slice of the flat buffer; `cursor` is
    // the running write position per bucket (stable fill keeps index order).
    let total: usize = counts.iter().sum();
    let mut offsets = Vec::with_capacity(counts.len());
    let mut acc = 0;
    for &count in &counts {
        offsets.push(acc);
        acc += count;
    }
    let mut cursor = offsets.clone();
    let mut flat = vec![0usize; total];
    for (i, worker) in workers.iter().enumerate() {
        if worker.parent.is_empty() {
            continue;
        }
        let bucket = by_parent[&*worker.parent];
        flat[cursor[bucket]] = i;
        cursor[bucket] += 1;
    }
    // Bucket 0: roots (ascending) then all records (ascending).
    for (i, worker) in workers.iter().enumerate() {
        if worker.parent.is_empty() {
            flat[cursor[0]] = i;
            cursor[0] += 1;
        }
    }
    for i in 0..n {
        flat[cursor[0]] = i;
        cursor[0] += 1;
    }

    // Sort every bucket by the defined sibling key. Bucket 0 is two
    // segments — the roots, then every record as the orphan/cycle
    // fallback — and each segment is sorted on its own so roots still
    // lead the walk. The input index is the final tie-break, which makes
    // the order a pure function of the record set plus the caller's list
    // order for exact duplicates, never of enumeration order.
    let sibling_key = |i: usize| {
        (
            workers[i].created,
            &*workers[i].name,
            &*workers[i].session,
            i,
        )
    };
    for bucket in 1..counts.len() {
        let start = offsets[bucket];
        flat[start..start + counts[bucket]]
            .sort_unstable_by(|&a, &b| sibling_key(a).cmp(&sibling_key(b)));
    }
    flat[..roots].sort_unstable_by(|&a, &b| sibling_key(a).cmp(&sibling_key(b)));
    flat[roots..roots + n].sort_unstable_by(|&a, &b| sibling_key(a).cmp(&sibling_key(b)));

    let mut seen = vec![false; n];
    let mut result = Vec::with_capacity(n);
    // (bucket, next child, depth). Only unseen records are emitted, so a
    // record reachable twice - or a parent cycle - cannot loop forever.
    let mut stack: Vec<(usize, usize, usize)> = vec![(0, 0, 0)];
    while let Some(&(bucket, position, depth)) = stack.last() {
        let start = offsets[bucket];
        if position >= counts[bucket] {
            stack.pop();
            continue;
        }
        if let Some(frame) = stack.last_mut() {
            frame.1 += 1;
        }
        let i = flat[start + position];
        if seen[i] {
            continue;
        }
        seen[i] = true;
        result.push((i, depth));
        let child_bucket = name_bucket[i];
        if child_bucket != 0 {
            stack.push((child_bucket, 0, depth + 1));
        }
    }
    result
}
