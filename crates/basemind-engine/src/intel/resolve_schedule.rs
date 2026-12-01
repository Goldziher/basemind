//! How one resolve chunk's files are laid out over the worker pool.
//!
//! Two properties of the per-file resolve make a plain `par_iter` over the chunk wasteful:
//!
//! * **Identical content resolves identically.** [`resolve_file`](crate::intel::resolve::resolve_file)
//!   is a pure function of the bytes, language, `precise` switch and JS/TS dialect, so files that
//!   share that key (vendored copies, generated twins, boilerplate `__init__.py`-style files) need
//!   one resolution between them. The per-file cache cannot catch these within a chunk: every
//!   twin looks up the blob before any of them has written it, so on a cold scan each twin ran the
//!   engines itself.
//! * **Cost is heavily skewed.** A stack-graph build over a large file runs orders of magnitude
//!   longer than over a small one. Scheduled in index order, a large file picked up late leaves
//!   the rest of the pool idle for its whole duration; scheduled heaviest-first, the long tasks
//!   start immediately and the small ones fill the gaps behind them.
//!
//! [`plan`] turns a chunk into groups of same-key files, heaviest group first. It decides only
//! *what runs when*: the caller still emits results in the chunk's original order, so the output
//! is identical to resolving every file independently.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::hash::Hash;

/// One schedulable file: its position in the chunk, the key under which its resolution is
/// interchangeable with another file's, and its source size as the cost estimate.
pub(crate) struct Item<K> {
    pub index: usize,
    pub key: K,
    pub weight: u64,
}

/// `items` grouped by key, heaviest group first. The first index of each group is its leader (the
/// lowest chunk position); the rest are followers that can reuse the leader's result. Groups of
/// equal weight keep chunk order, so the plan is deterministic.
pub(crate) fn plan<K: Hash + Eq>(items: impl IntoIterator<Item = Item<K>>) -> Vec<Vec<usize>> {
    let mut slot_of: HashMap<K, usize> = HashMap::new();
    let mut groups: Vec<(u64, Vec<usize>)> = Vec::new();
    for item in items {
        match slot_of.get(&item.key) {
            Some(&slot) => groups[slot].1.push(item.index),
            None => {
                slot_of.insert(item.key, groups.len());
                groups.push((item.weight, vec![item.index]));
            }
        }
    }
    groups.sort_by_key(|(weight, members)| (Reverse(*weight), members[0]));
    groups.into_iter().map(|(_, members)| members).collect()
}

#[cfg(test)]
#[path = "resolve_schedule_tests.rs"]
mod tests;
