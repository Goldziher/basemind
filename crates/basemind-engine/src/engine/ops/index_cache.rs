//! The per-generation memo behind `index_status`: the figures that cost a pass over every indexed
//! file (language and role counts, the largest files, the import graph's most-imported files) are
//! computed once per index generation and answered from memory after.

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::engine::ops::index::{MOST_IMPORTED_LISTED, files_by_role, large_files, listed_by_kind};
use crate::engine::types::index::LargeFiles;
use crate::engine::types::overview::ImportedFile;
use crate::engine::workspace::Workspace;

/// What a status answer derives from the whole file map.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct IndexAggregates {
    pub(crate) total_size_bytes: u64,
    pub(crate) languages: BTreeMap<String, usize>,
    pub(crate) listed: BTreeMap<String, usize>,
    pub(crate) roles: BTreeMap<String, usize>,
    pub(crate) large_files: LargeFiles,
    pub(crate) most_imported: Vec<ImportedFile>,
}

impl Workspace {
    /// The figures `index_status` derives from every indexed file, from one pass over `store`.
    pub(super) fn compute_aggregates(&self, store: &crate::store::Store) -> IndexAggregates {
        let mut languages: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_size_bytes: u64 = 0;
        for entry in store.index.files.values() {
            *languages.entry(entry.language.as_str().to_owned()).or_insert(0) += 1;
            total_size_bytes = total_size_bytes.saturating_add(entry.size_bytes);
        }
        // No graph (no index view in this session) is no list, not a failed status.
        let most_imported = crate::engine::import_graph::import_graph_held(self, store)
            .map(|graph| crate::engine::ops::overview::most_imported(&graph, MOST_IMPORTED_LISTED).0)
            .unwrap_or_default();
        IndexAggregates {
            total_size_bytes,
            languages,
            listed: listed_by_kind(&store.index.listed),
            roles: files_by_role(
                &crate::config::PathRoles::from_scan(&self.config.scan),
                store.index.files.keys(),
            ),
            large_files: large_files(&store.index.files),
            most_imported,
        }
    }
}

/// What an [`IndexAggregates`] was computed for. The generation is read before the store snapshot the
/// aggregates come from, so a snapshot newer than its key can only be filed under an older key. The cache generation moves on every rescan, watcher
/// publish and daemon refresh; the two counts guard a store that changed without a bump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AggregateKey {
    pub(crate) generation: u32,
    pub(crate) files: usize,
    pub(crate) listed: usize,
}

/// The aggregates of the last key asked for.
#[derive(Default)]
pub(crate) struct AggregateCache {
    slot: Mutex<Option<(AggregateKey, Arc<IndexAggregates>)>>,
}

impl AggregateCache {
    /// The aggregates for `key`: the kept ones when `key` is the one they were computed for, else
    /// `compute`d and kept in their place. Concurrent callers of one key wait on one computation.
    pub(crate) fn get_or_compute(
        &self,
        key: AggregateKey,
        compute: impl FnOnce() -> IndexAggregates,
    ) -> Arc<IndexAggregates> {
        let mut slot = self.slot.lock();
        if let Some((kept, aggregates)) = slot.as_ref()
            && *kept == key
        {
            return Arc::clone(aggregates);
        }
        let aggregates = Arc::new(compute());
        *slot = Some((key, Arc::clone(&aggregates)));
        aggregates
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn aggregates(total: u64) -> IndexAggregates {
        IndexAggregates {
            total_size_bytes: total,
            languages: BTreeMap::new(),
            listed: BTreeMap::new(),
            roles: BTreeMap::new(),
            large_files: LargeFiles {
                threshold_lines: 1,
                count: 0,
                largest: Vec::new(),
            },
            most_imported: Vec::new(),
        }
    }

    fn key(generation: u32, files: usize) -> AggregateKey {
        AggregateKey {
            generation,
            files,
            listed: 0,
        }
    }

    #[test]
    fn aggregates_are_computed_once_per_generation_and_again_after_it_moves() {
        let cache = AggregateCache::default();
        let computed = Cell::new(0_u64);
        let ask = |key| {
            cache.get_or_compute(key, || {
                computed.set(computed.get() + 1);
                aggregates(computed.get())
            })
        };

        assert_eq!(ask(key(1, 10)).total_size_bytes, 1);
        assert_eq!(ask(key(1, 10)).total_size_bytes, 1, "a repeat answers from the memo");
        assert_eq!(ask(key(1, 10)).total_size_bytes, 1);
        assert_eq!(computed.get(), 1, "three calls of one generation compute once");

        assert_eq!(ask(key(2, 10)).total_size_bytes, 2, "a moved generation recomputes");
        assert_eq!(ask(key(2, 11)).total_size_bytes, 3, "a changed file count recomputes");
        assert_eq!(ask(key(2, 11)).total_size_bytes, 3);
        assert_eq!(computed.get(), 3);
    }

    #[test]
    fn aggregates_of_an_older_generation_never_answer_a_newer_key() {
        let cache = AggregateCache::default();
        // A status call that read generation 1 before a publish computes from the newer snapshot...
        assert_eq!(cache.get_or_compute(key(1, 10), || aggregates(7)).total_size_bytes, 7);
        // ...and the call that reads generation 2 must not be served that memo.
        assert_eq!(cache.get_or_compute(key(2, 10), || aggregates(8)).total_size_bytes, 8);
        // A late call still holding generation 1 recomputes rather than reusing generation 2's.
        assert_eq!(cache.get_or_compute(key(1, 10), || aggregates(9)).total_size_bytes, 9);
    }
}
