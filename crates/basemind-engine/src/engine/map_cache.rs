//! The in-RAM map over a workspace's index: [`MapCache`], the snapshot every cache-reading tool
//! loads once per call.

use std::sync::Arc;

use crate::config::list_only::ListedEntry;
use crate::engine::l1_cache;
use crate::engine::l1_shared::Outlines;
use crate::engine::name_index::{self, NameIndex};
use crate::engine::paged_map::PagedSet;
use crate::engine::term_index_disk;
use crate::extract::FileMapL1;
use crate::path::RelPath;
use crate::store::Store;

pub struct MapCache {
    /// Symbol-free view of every indexed file. Permanent and O(files) — never O(symbols).
    files: l1_cache::FileIndexView,
    /// The only place a decoded [`FileMapL1`] lives: a byte-charged, read-through LRU keyed by
    /// content hash. Shared with the snapshot this cache was derived from, so an incremental
    /// rescan is a refcount bump rather than a rebuild.
    l1: Arc<l1_cache::L1Cache>,
    /// Searchable symbol-name / import text of every file, built on first use (or by the cache
    /// warm) and patched rather than rebuilt by [`with_delta`](Self::with_delta). Backs the
    /// substring sweeps of `symbols` and `dependents`.
    terms: std::sync::OnceLock<Arc<crate::engine::term_index::TermIndex>>,
    /// Where the term index is persisted (`views/<view>/term_index.bin`, [`crate::engine::term_index_disk`]):
    /// read on first use instead of projecting every outline, written after a build from the
    /// outlines. `None` for a map with no store behind it.
    terms_sidecar: Option<std::path::PathBuf>,
    /// The distinct symbol names of this map's files ([`crate::engine::name_index`]), set once
    /// [`names`](Self::names) has read it from `term_names.bin` or derived it from the term index.
    /// Never patched: a snapshot derived by [`with_delta`](Self::with_delta) starts without one, so a
    /// name list is only ever the list of the file view it was built for.
    names: std::sync::OnceLock<Arc<NameIndex>>,
    /// Every indexed HTTP route, bucketed for `code_refs` route linking, built on first use from the
    /// term index. Never patched: a snapshot derived by [`with_delta`](Self::with_delta) builds its
    /// own, so each page and lookup reads the routes of the map it was answered from.
    routes: std::sync::OnceLock<Arc<crate::engine::refs::routes::Routes>>,
    /// Every path of the document tier (markdown, config, data, PDFs ...), sorted. The code map
    /// holds code only, so decision records (`docs/adr/*.md`) and path citations to prose / config
    /// files resolve against this set instead of [`Self::files`]. Projected straight from the index
    /// (no blob or LanceDB read) by every build, and patched from the paths of a delta.
    pub(crate) doc_paths: Arc<PagedSet<RelPath>>,
    /// Every list-only file (`[scan] list_only`) with its stat data, sorted by path. Known to
    /// exist, never read: `find_files` lists them and `index_status` counts them, no search tool
    /// reads them. Projected from the index by every build; a delta keeps the previous set when the
    /// index's is the same.
    pub(crate) listed: Arc<Vec<(RelPath, ListedEntry)>>,
}

/// File name of the persisted term index inside a view directory.
const TERM_INDEX_FILE: &str = "term_index.bin";

/// File name of the persisted distinct-name list inside a view directory.
const NAME_INDEX_FILE: &str = "term_names.bin";

/// Where `store` persists its term index.
fn terms_sidecar_of(store: &Store) -> std::path::PathBuf {
    store.view_dir.join(TERM_INDEX_FILE)
}

/// The sorted list-only files of `store`'s index.
fn listed_of(store: &Store) -> Arc<Vec<(RelPath, ListedEntry)>> {
    let mut listed: Vec<(RelPath, ListedEntry)> = store
        .index
        .listed
        .iter()
        .map(|(path, entry)| (path.clone(), *entry))
        .collect();
    listed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Arc::new(listed)
}

/// The sorted document-tier paths of `store`'s index.
fn doc_paths_of(store: &Store) -> Arc<PagedSet<RelPath>> {
    Arc::new(PagedSet::from_unsorted(store.index.doc_files.keys().cloned().collect()))
}

impl MapCache {
    /// Build the read stack's map over `store`, with the outline cache `outlines` names: one of the
    /// map's own charged against a byte budget (a bare `u64`, `0` = unbounded), or the cache the host
    /// shares between its read stacks ([`crate::engine::l1_shared`]).
    ///
    /// Unlike the whole-corpus map this replaces, `build` decodes NO L1 blobs: it projects the
    /// index into [`l1_cache::FileIndexView`] and leaves the outlines to be faulted in on demand.
    pub fn build<'a>(store: &Store, outlines: impl Into<Outlines<'a>>) -> Self {
        let l1 = outlines.into().cache_for(store);
        let files = l1_cache::FileIndexView::build(store, &l1.pools().strings);
        Self {
            files,
            l1,
            terms: Default::default(),
            terms_sidecar: Some(terms_sidecar_of(store)),
            names: Default::default(),
            routes: Default::default(),
            doc_paths: doc_paths_of(store),
            listed: listed_of(store),
        }
    }

    /// An empty map cache: the placeholder a `serve` boots with while the real [`build`](Self::build)
    /// runs in the background (see `mcp::background::spawn_cache_warm`). Deferring the index
    /// projection off the startup path is what lets the MCP `initialize`/`tools/list` handshake
    /// answer immediately. Cache-reading tools await
    /// `ServerState::await_cache_ready` before reading,
    /// so they observe the built map, never this placeholder.
    pub(crate) fn empty() -> Self {
        Self {
            files: l1_cache::FileIndexView::default(),
            l1: Arc::new(l1_cache::L1Cache::placeholder()),
            terms: Default::default(),
            terms_sidecar: None,
            names: Default::default(),
            routes: Default::default(),
            doc_paths: Default::default(),
            listed: Default::default(),
        }
    }

    /// Build a cache over a synthetic, blob-less corpus. Test-only seam: hand-built outlines that
    /// no scan produced have no store to be read back from, so they are seeded straight into the
    /// L1 cache.
    #[cfg(test)]
    pub(crate) fn from_synthetic(files: Vec<(crate::path::RelPath, FileMapL1)>) -> Self {
        let l1 = Arc::new(l1_cache::L1Cache::new(std::path::PathBuf::new(), 0));
        let mut metas: Vec<(crate::path::RelPath, l1_cache::FileMeta)> = Vec::with_capacity(files.len());
        for (path, map) in files {
            let hash_hex = format!("synthetic-{}", path.to_str_lossy());
            let meta = l1_cache::FileMeta {
                hash_hex: hash_hex.as_str().into(),
                language: map.language.as_str().into(),
                size_bytes: map.size_bytes,
                mtime_ns: 0,
                extract_epoch: map.extract_epoch,
                content_key: None,
                lines: 0,
            };
            l1.seed(&hash_hex, Arc::new(map));
            metas.push((path, meta));
        }
        Self {
            files: l1_cache::FileIndexView::from_pairs(metas),
            l1,
            terms: Default::default(),
            terms_sidecar: None,
            names: Default::default(),
            routes: Default::default(),
            doc_paths: Default::default(),
            listed: Default::default(),
        }
    }

    /// The outline cache this map reads through and the files its own view covers.
    pub(crate) fn outline_status(&self) -> crate::engine::types::index::OutlineCacheStatus {
        crate::engine::types::index::OutlineCacheStatus {
            stack_files: self.files.len(),
            ..self.l1.residency()
        }
    }

    /// Number of indexed files this map covers.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether this map covers no file.
    pub fn is_empty(&self) -> bool {
        self.files.len() == 0
    }

    /// Whether `path` is one of the indexed files. Answered from the symbol-free view, so it costs
    /// no blob read.
    pub fn contains(&self, path: &crate::path::RelPath) -> bool {
        self.files.contains(path)
    }

    /// Whether `path` is a tracked document (non-code file in the document tier).
    pub(crate) fn contains_doc(&self, path: &crate::path::RelPath) -> bool {
        self.doc_paths.contains(path)
    }

    /// What the index recorded about `path`'s content, without faulting in its outline.
    pub(crate) fn meta(&self, path: &crate::path::RelPath) -> Option<&l1_cache::FileMeta> {
        self.files.get(path)
    }

    /// The language recorded for `path` at scan time, without faulting in its outline.
    pub(crate) fn language_of(&self, path: &crate::path::RelPath) -> Option<&str> {
        self.files.get(path).map(|meta| &*meta.language)
    }

    /// Every indexed path, in sorted order.
    pub fn paths(&self) -> impl Iterator<Item = &crate::path::RelPath> {
        self.files.keys()
    }

    /// Every indexed path with its symbol-free metadata, in sorted order. The whole surface a
    /// path/language/size filter needs, with no L1 decode anywhere.
    pub(crate) fn file_metas(&self) -> impl Iterator<Item = (&crate::path::RelPath, &l1_cache::FileMeta)> {
        self.files.iter()
    }

    /// The decoded outline for one file — the point-lookup path. A hit is a pointer clone; a miss
    /// is one blob read, which is exactly what the old whole-corpus build paid per file up front.
    pub fn get(&self, path: &crate::path::RelPath) -> Option<Arc<FileMapL1>> {
        let meta = self.files.get(path)?;
        self.l1.load(&meta.hash_hex, meta.extract_epoch)
    }

    /// The decoded outline of the content `hash_hex`, whichever path holds it. Outlines are keyed
    /// by content, so this is the outline of an index entry however old this snapshot's file view
    /// is next to the store the entry came from. `extract_epoch` is that entry's epoch, so an
    /// outline cached before a refresh rewrote the blob is not served for it.
    pub(crate) fn outline_of_content(&self, hash_hex: &str, extract_epoch: u16) -> Option<Arc<FileMapL1>> {
        self.l1.load(hash_hex, extract_epoch)
    }

    /// The term index, on first use read from its persisted sidecar when that is exactly a
    /// projection of this map's files, else built from one corpus stream (and persisted for the next
    /// process). Later calls (and the snapshots derived by [`with_delta`](Self::with_delta)) reuse it.
    pub fn terms(&self) -> &crate::engine::term_index::TermIndex {
        self.terms.get_or_init(|| {
            let interning = self.interning(&self.files);
            if let Some(path) = &self.terms_sidecar
                && let Some(loaded) = term_index_disk::load(path, &self.files, &interning)
            {
                self.persist_names(&loaded);
                return Arc::new(loaded);
            }
            let built = Arc::new(crate::engine::term_index::TermIndex::build_interned(
                &interning,
                |visit| self.for_each(|path, l1| visit(path, l1)),
            ));
            self.persist_terms_of(&built);
            built
        })
    }

    /// Persist the term index when this map has built one and the sidecar is not already its
    /// projection: after a rescan derived the map by patching, the sidecar names the previous files.
    /// A no-op while the index is unbuilt, so a rescan never pays for projecting outlines nobody
    /// searched.
    pub(crate) fn persist_terms(&self) {
        let (Some(path), Some(terms)) = (&self.terms_sidecar, self.terms.get()) else {
            return;
        };
        if term_index_disk::is_current(path, &self.files) {
            self.persist_names(terms);
        } else {
            self.persist_terms_of(terms);
        }
    }

    fn persist_terms_of(&self, terms: &crate::engine::term_index::TermIndex) {
        let Some(path) = &self.terms_sidecar else { return };
        if let Err(error) = term_index_disk::write(path, &self.files, terms) {
            tracing::debug!(path = %path.display(), %error, "term index sidecar not written");
        }
        self.persist_names(terms);
    }

    /// Where the distinct-name list is persisted: beside the term index.
    fn names_sidecar(&self) -> Option<std::path::PathBuf> {
        self.terms_sidecar
            .as_deref()
            .map(|path| path.with_file_name(NAME_INDEX_FILE))
    }

    /// The name list of `terms`, derived once for this map, or `None` when `terms` does not cover
    /// every file of the view (a list of fewer names would answer a search with fewer hits).
    fn derived_names(&self, terms: &crate::engine::term_index::TermIndex) -> Option<&Arc<NameIndex>> {
        (terms.len() == self.files.len()).then(|| self.names.get_or_init(|| Arc::new(NameIndex::from_terms(terms))))
    }

    /// Persist the name list of `terms` unless the sidecar already is this view's.
    fn persist_names(&self, terms: &crate::engine::term_index::TermIndex) {
        let Some(path) = self.names_sidecar() else { return };
        if name_index::is_current(&path, &self.files) {
            return;
        }
        if let Some(names) = self.derived_names(terms) {
            self.write_names(&path, names);
        }
    }

    fn write_names(&self, path: &std::path::Path, names: &NameIndex) {
        if let Err(error) = name_index::write(path, &self.files, names) {
            tracing::debug!(path = %path.display(), %error, "name index sidecar not written");
        }
    }

    /// The distinct symbol names of this map's files: read from their sidecar when it is exactly
    /// this view's, else derived from the term index when that is resident. `None` when neither is
    /// available, so a caller that needs the names without the term index falls back to the term
    /// sweep (which builds, and persists, both).
    pub(crate) fn names(&self) -> Option<Arc<NameIndex>> {
        if let Some(names) = self.names.get() {
            return Some(Arc::clone(names));
        }
        if let Some(loaded) = self
            .names_sidecar()
            .and_then(|path| name_index::load(&path, &self.files))
        {
            return Some(Arc::clone(self.names.get_or_init(|| Arc::new(loaded))));
        }
        let terms = self.terms.get()?;
        let names = Arc::clone(self.derived_names(terms)?);
        if let Some(path) = self.names_sidecar() {
            self.write_names(&path, &names);
        }
        Some(names)
    }

    /// This map with its term index persisted at `path`.
    #[cfg(test)]
    pub(crate) fn with_terms_sidecar(mut self, path: std::path::PathBuf) -> Self {
        self.terms_sidecar = Some(path);
        self
    }

    /// Where this map's term index shares projections: the outline cache's pool, keyed by the
    /// content hash `files` records for a path and the epoch of the outline loaded for it.
    fn interning<'a>(&'a self, files: &'a l1_cache::FileIndexView) -> crate::engine::term_index::Interning<'a> {
        crate::engine::term_index::Interning::new(&self.l1.pools().terms, move |path| {
            files.get(path).map(|meta| Arc::clone(&meta.hash_hex))
        })
    }

    /// The route table ([`crate::engine::refs::routes::Routes`]), building it on first use.
    pub(crate) fn routes(&self) -> Arc<crate::engine::refs::routes::Routes> {
        Arc::clone(
            self.routes
                .get_or_init(|| Arc::new(crate::engine::refs::routes::Routes::of(self))),
        )
    }

    /// Stream every `(path, outline)` in path order, stopping early when `f` returns `false`.
    ///
    /// The whole-corpus read primitive. Consumers project into a compact structure and drop the
    /// outline, so the corpus is never simultaneously materialised — the invariant the old
    /// `for (path, l1) in &cache.by_path` loop violated by construction.
    pub(crate) fn for_each_while<F>(&self, f: F)
    where
        F: FnMut(&crate::path::RelPath, &FileMapL1) -> bool,
    {
        l1_cache::stream_while(&self.files, &self.l1, f);
    }

    /// `for_each_while` for a consumer that always runs to completion.
    pub fn for_each<F>(&self, mut f: F)
    where
        F: FnMut(&crate::path::RelPath, &FileMapL1),
    {
        self.for_each_while(|path, l1| {
            f(path, l1);
            true
        });
    }

    /// The L1 cache backing this map. The budget tests read its counters.
    #[cfg(any(test, feature = "test-support"))]
    pub fn l1_cache(&self) -> &l1_cache::L1Cache {
        &self.l1
    }

    /// Incrementally derive a fresh cache from `self` for a **scoped** (watcher) rescan: patch the
    /// file view for the changed paths only and carry the L1 cache forward by refcount. This avoids
    /// `build`'s whole-corpus index projection on every debounced batch, which is what pegged
    /// multi-core CPU on gitignored / nested-`.basemind` churn (issue #33).
    ///
    /// Sharing the L1 cache across the two snapshots is safe because it is keyed by CONTENT HASH:
    /// an updated path's new view entry names a new hash, so a reader still holding `self` keeps
    /// resolving the old hash and cannot observe the newer content. An extract-epoch refresh keeps
    /// the hash and rewrites the blob; the new view entry names the newer epoch, which the cache
    /// does not answer from an outline decoded under an older one.
    ///
    /// The outlines of the content `updated` and `removed` paths named before are dropped from the
    /// shared L1 cache once no path of the new view names them (see
    /// `L1Cache::forget_superseded`).
    pub fn with_delta(
        &self,
        store: &Store,
        updated: &[crate::path::RelPath],
        removed: &[crate::path::RelPath],
    ) -> Self {
        self.with_delta_docs(store, updated, removed, None)
    }

    /// [`with_delta`](Self::with_delta) with the document set of `store` when the caller has
    /// already computed it: a replaced document is no path of the code delta, so patching from the
    /// delta alone would keep the old one.
    fn with_delta_docs(
        &self,
        store: &Store,
        updated: &[crate::path::RelPath],
        removed: &[crate::path::RelPath],
        doc_paths: Option<Arc<PagedSet<RelPath>>>,
    ) -> Self {
        let superseded: ahash::AHashSet<&str> = updated
            .iter()
            .chain(removed)
            .filter_map(|path| self.files.get(path))
            .map(|meta| &*meta.hash_hex)
            .collect();
        // An extract-epoch refresh rewrote the blob under the same hash: the outline decoded from
        // the replaced blob must not be served for it, whoever still names the hash.
        for path in updated {
            if let (Some(old), Some(entry)) = (self.files.get(path), store.index.files.get(path))
                && *old.hash_hex == *entry.hash_hex
                && old.extract_epoch != entry.extract_epoch
            {
                self.l1.forget(&old.hash_hex);
            }
        }
        let next = Self {
            files: self.files.with_delta(store, &self.l1.pools().strings, updated, removed),
            l1: Arc::clone(&self.l1),
            terms: Default::default(),
            terms_sidecar: Some(terms_sidecar_of(store)),
            names: Default::default(),
            routes: Default::default(),
            doc_paths: doc_paths.unwrap_or_else(|| self.doc_paths_patched(store, updated, removed)),
            listed: self.listed_refreshed(store),
        };
        self.l1.forget_superseded(superseded, &next.files);
        if let Some(terms) = self.terms.get() {
            let _ = next.terms.set(Arc::new(terms.patched_interned(
                &next.interning(&next.files),
                updated,
                removed,
                |p| next.get(p),
            )));
        }
        next
    }

    /// The list-only files of `store`: this map's set when it is the same, so a scan that changed
    /// none keeps the allocation.
    fn listed_refreshed(&self, store: &Store) -> Arc<Vec<(RelPath, ListedEntry)>> {
        let fresh = listed_of(store);
        if fresh == self.listed {
            Arc::clone(&self.listed)
        } else {
            fresh
        }
    }

    /// The stat data of `path` when it is a list-only file.
    pub(crate) fn listed_entry(&self, path: &RelPath) -> Option<&ListedEntry> {
        self.listed
            .binary_search_by(|(listed, _)| listed.cmp(path))
            .ok()
            .map(|at| &self.listed[at].1)
    }

    /// The document paths of `store`, patched from this map's for the paths of a delta: each one is
    /// a document exactly when `store` indexes it as one.
    ///
    /// A scoped scan that falls back to a full pass drops vanished documents without reporting
    /// them, so a patched set that does not hold as many paths as `store` indexes documents missed
    /// one, and the set is projected from `store` instead.
    fn doc_paths_patched(&self, store: &Store, updated: &[RelPath], removed: &[RelPath]) -> Arc<PagedSet<RelPath>> {
        let edits: Vec<(RelPath, bool)> = updated
            .iter()
            .chain(removed)
            .map(|path| (path, store.index.doc_files.contains_key(path)))
            .filter(|(path, present)| self.doc_paths.contains(path) != *present)
            .map(|(path, present)| (path.clone(), present))
            .collect();
        let patched = if edits.is_empty() {
            Arc::clone(&self.doc_paths)
        } else {
            Arc::new(self.doc_paths.patched(edits))
        };
        if patched.len() == store.index.doc_files.len() {
            patched
        } else {
            doc_paths_of(store)
        }
    }

    /// The map of `store` derived from this one, or `None` when it would map `store` exactly as
    /// this one does.
    ///
    /// A rescan publishes a new index; rebuilding the map over it started a fresh L1 cache, and the
    /// term-index warm that follows a build then decoded every outline of the repository again,
    /// however few files the scan changed. Instead the paths a [`build`](Self::build) would map
    /// differently are found by comparing the whole index against this map's view
    /// (`FileIndexView::diff`), and [`with_delta`](Self::with_delta)
    /// applies exactly those, so the result is the map `build` would produce, while unchanged
    /// outlines stay decoded. The diff is taken from the store, never from a scan's report of what it
    /// touched, so a path a report missed cannot leave the map stale.
    ///
    /// `None` is what keeps a no-op daemon scan from transiently doubling the map's residency. The
    /// boot placeholder, or a cache over other blob directories than `store` reads, is rebuilt.
    /// `outlines` is where a rebuilt map takes its outline cache from, as for [`build`](Self::build).
    pub fn refreshed<'a>(&self, store: &Store, outlines: impl Into<Outlines<'a>>) -> Option<Self> {
        if !self.l1.serves(store) {
            return Some(Self::build(store, outlines));
        }
        let (updated, removed) = self.files.diff(store);
        let doc_paths = doc_paths_of(store);
        let unchanged = removed.is_empty()
            && doc_paths == self.doc_paths
            && *listed_of(store) == *self.listed
            && updated.is_empty();
        if unchanged {
            return None;
        }
        Some(self.with_delta_docs(store, &updated, &removed, Some(doc_paths)))
    }
}

#[cfg(test)]
#[path = "map_cache_budget_tests.rs"]
mod map_cache_budget_tests;

#[cfg(test)]
#[path = "map_cache_delta_tests.rs"]
mod map_cache_delta_tests;

#[cfg(test)]
#[path = "map_cache_patch_cost_tests.rs"]
mod map_cache_patch_cost_tests;

#[cfg(test)]
#[path = "map_cache_routes_tests.rs"]
mod map_cache_routes_tests;

#[cfg(test)]
#[path = "map_cache_term_sidecar_tests.rs"]
mod map_cache_term_sidecar_tests;
