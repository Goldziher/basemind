//! The `symbol_id` → the definitions that carry it, built once per index generation.
//!
//! A `symbol_id` names a definition's identity — language, qualified name, kind and parameter types
//! — not its file, so resolving one means reading every indexed outline. `code_refs` and `git_log`
//! resolve one per call, so the map is kept until the index changes rather than rebuilt every time.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use ahash::AHashMap;

use super::workspace::Workspace;
use crate::path::RelPath;

/// One place a `symbol_id` names.
#[derive(Clone)]
pub(crate) struct IdPlace {
    pub path: RelPath,
    pub name: String,
    pub line: u32,
}

/// Every place each id names.
type Places = AHashMap<String, Vec<IdPlace>>;

/// A map and the index generation it was built for.
type Current = Option<(u32, Places)>;

/// A map from `symbol_id` to every definition carrying it, valid for one index generation.
#[derive(Default)]
pub(crate) struct SymbolIdCache {
    current: Mutex<Current>,
    builds: AtomicU64,
}

impl SymbolIdCache {
    /// The places `id` names, built on the first call in a generation. `None` when no definition
    /// carries the id.
    pub(crate) fn places(&self, ws: &Workspace, id: &str) -> Option<Vec<IdPlace>> {
        let generation = ws.cache_generation.load(Ordering::Relaxed);
        {
            let current = self.current.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Some((built, map)) = current.as_ref()
                && *built == generation
            {
                return map.get(id).cloned();
            }
        }
        let map = build(ws);
        self.builds.fetch_add(1, Ordering::Relaxed);
        let places = map.get(id).cloned();
        let mut current = self.current.lock().unwrap_or_else(|poison| poison.into_inner());
        *current = Some((generation, map));
        places
    }

    /// How many times the map was built. Test-only: a cached resolution must not build a second
    /// time until the index changes.
    #[cfg(all(test, any(feature = "code-intel-js", feature = "code-intel-stack")))]
    pub(crate) fn builds(&self) -> u64 {
        self.builds.load(Ordering::Relaxed)
    }
}

fn build(ws: &Workspace) -> AHashMap<String, Vec<IdPlace>> {
    let started = std::time::Instant::now();
    let store = ws.store_read();
    let cache = ws.cache.load_full();
    let mut map: AHashMap<String, Vec<IdPlace>> = AHashMap::new();
    for path in store.index.files.keys() {
        let Some((_, l1)) = crate::engine::freshness::indexed_outline(&store, &cache, path) else {
            continue;
        };
        let ids = crate::extract::symbol_id::symbol_ids(&l1.language, &l1.symbols);
        for (symbol, id) in l1.symbols.iter().zip(ids) {
            map.entry(id).or_default().push(IdPlace {
                path: path.clone(),
                name: symbol.name.clone(),
                line: symbol.start_row + 1,
            });
        }
    }
    tracing::debug!(
        symbols = map.len(),
        elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        "symbol_id map built"
    );
    map
}
