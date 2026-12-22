//! A workspace's writes: the in-process rescan into its own store, publishing a store another
//! process wrote, the deferred map warm and the blob sweep. Each runs on the calling thread; the
//! host decides which thread that is (the MCP adapter spawns them, the CLI and an embedder call them).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::engine::MapCache;
use crate::engine::error::EngineError;
use crate::engine::workspace::Workspace;
use crate::path::{RelPath, is_external_key, normalize_query_path};
use crate::scanner::{EmbedMode, FileResult, FileStatus, ScanError, ScanObserver, ScanReport};
use crate::store::Store;

/// Owed documents a resumed embedding pass embeds per scoped scan: few enough that a read waiting
/// on the store write lock waits seconds, not the whole pass.
#[cfg(feature = "documents")]
pub const RESUME_BATCH_DOCUMENTS: usize = 32;

/// The only thing a rescan wants out of a scan's per-file outcomes: which paths to fold into
/// the cache delta, and which to drop from it. A restamped path is folded in like an updated one:
/// its content is unchanged, but the stamp the map holds for it moved.
///
/// A [`ScanObserver`] rather than a filter over a collected `Vec`, because the two projections here
/// are all that ever needed to survive a file's result — the status, the buffered index entry and
/// the pending batches never leave the drive chunk.
#[derive(Default)]
pub struct RescanPaths {
    pub(crate) updated: Vec<RelPath>,
    pub(crate) removed: Vec<RelPath>,
}

impl ScanObserver for RescanPaths {
    fn on_file(&mut self, result: FileResult) {
        match result.status {
            FileStatus::Updated { .. } => self.updated.push(RelPath::from(result.path.as_str())),
            FileStatus::Removed => self.removed.push(RelPath::from(result.path.as_str())),
            _ => {}
        }
    }

    fn on_restamp(&mut self, path: &str) {
        self.updated.push(RelPath::from(path));
    }
}

/// The error a refused or failed rescan answers with. Another process writing this workspace is the
/// caller's to retry or rescan through: [`EngineError::Busy`], which the CLI exits `3` for as it does
/// for every other lock contention. A store that cannot be read and an index that cannot be written
/// name their repair (`scan_error` in `src/engine/error.rs`).
pub fn rescan_error(error: &ScanError) -> EngineError {
    match error {
        ScanError::Store(_) | ScanError::IndexFault(_) => {
            tracing::warn!(error = %error, "a rescan failed; the reply carries the settled message");
            super::error::scan_error(error).in_context("rescan")
        }
        _ => EngineError::internal(format!("rescan: {error}")),
    }
}

impl Workspace {
    /// Run the scanner into this workspace's own store and refresh the in-RAM map, returning the
    /// raw [`ScanReport`]. The `index_rescan` operation, the startup auto-scan and the serve watcher
    /// all go through this one scan + map-swap path against the workspace's own `Store`, so none of
    /// them releases or collides with the index lock the process already holds.
    ///
    /// Holds the store write lock for the duration of the scan; reads block while it runs
    /// (acceptable for small/medium repos — a rescan is agent-triggered, not per-request).
    /// `scoped_paths` limits the scan to those absolute paths under the root; `None` runs a full
    /// working-tree scan. `named` says the paths came from a person or an agent, not from the
    /// watcher: a named file that reads as unchanged has its blob validated.
    pub fn rescan(
        &self,
        scoped_paths: Option<Vec<PathBuf>>,
        embed: EmbedMode,
        named: bool,
    ) -> Result<ScanReport, EngineError> {
        let _span =
            crate::spans::op_in_view_of("rescan", &self.identity.workspace, crate::store::VIEW_WORKING).entered();
        if self.read_only {
            return Err(EngineError::unavailable(
                "this basemind serve is read-only: another serve process holds the write lock for \
                 this repo, so it owns index refresh. Reads are served from the shared index; run \
                 rescans from the lock-holding serve (or close it and retry).",
            ));
        }
        // The last in-process full-tree walk that the CLI's own guard does not cover (issue #62). The
        // tool-subcommand dispatcher never calls `guard_workspace_root`, so the `index_rescan` tool and
        // the boot/watcher scans reach `crate::scanner::scan` here. Guarding at this single funnel
        // covers all of them; it does NOT cover the read-only store open that
        // `cli::context::build_engine` already performed, so a refused root can still have had its
        // cache directory created by that point.
        //
        // Used as a pure admission check: the scan keeps running against `self.root`, not the
        // resolved path. This workspace's store, `MapCache` and any scoped paths were all built from
        // that exact spelling, so swapping in a differently-spelled-but-equal root here would make
        // `strip_prefix` miss every scoped path. Resolution belongs where the root is first chosen.
        crate::config::root_guard::workspace_root_verdict_at(&self.root, &self.cache_dir()).map_err(|refusal| {
            EngineError::unavailable(crate::config::root_guard::refusal_message(&self.root, refusal))
        })?;

        let was_scoped = scoped_paths.is_some();
        let (report, RescanPaths { updated, removed }) = self
            .scan_into_store(scoped_paths, embed, named)
            .inspect_err(|_| {
                // A scan that fails while flushing may already have replaced entries in the store.
                self.note_index_changed();
            })
            .map_err(|e| rescan_error(&e))?;

        if was_scoped && updated.is_empty() && removed.is_empty() {
            return Ok(report);
        }

        let new_cache = {
            let store = self.store_read();
            let corpus_bytes: u64 = store.index.files.values().map(|e| e.size_bytes).sum();
            self.corpus_bytes.store(corpus_bytes, Ordering::Relaxed);
            let current = self.cache.load();
            if was_scoped {
                Some(current.with_delta(&store, &updated, &removed))
            } else {
                current.refreshed(&store, self.outlines())
            }
        };
        if let Some(cache) = new_cache {
            let cache = Arc::new(cache);
            self.cache.store(Arc::clone(&cache));
            if !was_scoped {
                // A whole-tree pass is rare enough to carry the term index to disk; a watcher batch
                // is not, and the next process rebuilds the one it patched.
                cache.persist_terms();
            }
        }
        self.note_index_changed();

        Ok(report)
    }

    /// Resume an embedding pass a killed process left unfinished. The documents the store records as
    /// owing vectors are embedded by scoped scans of `RESUME_BATCH_DOCUMENTS` each, every one
    /// holding the store write lock only while it runs, so a read (a `docs_search` answering from the
    /// keyword lane) waits for one batch rather than for the whole pass. A whole working-tree pass
    /// then pays whatever the batches could not reach (a dependency's documentation, an extra root,
    /// a document added since) and settles the progress record.
    pub fn resume_embedding(&self) -> Result<ScanReport, EngineError> {
        let _op = crate::spans::op_in_view_of("resume_embedding", &self.identity.workspace, crate::store::VIEW_WORKING)
            .entered();
        let _span = crate::spans::embed_pass().entered();
        #[cfg(feature = "documents")]
        self.embed_owed_documents(RESUME_BATCH_DOCUMENTS, &mut |_| {})?;
        self.rescan(None, EmbedMode::Inline, false)
    }

    /// The batched half of [`resume_embedding`](Self::resume_embedding): `batch_documents` owed
    /// documents per scoped scan, the progress record advanced after each, and `after_batch` handed
    /// the count embedded so far, with the write lock released.
    #[cfg(feature = "documents")]
    fn embed_owed_documents(
        &self,
        batch_documents: usize,
        after_batch: &mut dyn FnMut(usize),
    ) -> Result<(), EngineError> {
        self.embed_owed_documents_through(batch_documents, after_batch, &mut |batch| {
            self.rescan(Some(batch), EmbedMode::Inline, false).map(drop)
        })
    }

    /// [`embed_owed_documents`](Self::embed_owed_documents) with the scan of each batch supplied by
    /// the caller: a daemon-hosted workspace, whose writer is the daemon's pool, runs it there, so
    /// the pool's store lock is released between batches as this process's own is.
    #[cfg(feature = "documents")]
    pub fn embed_owed_documents_through(
        &self,
        batch_documents: usize,
        after_batch: &mut dyn FnMut(usize),
        scan_batch: &mut dyn FnMut(Vec<PathBuf>) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        let owed = crate::embed_progress::owed_doc_paths(&self.store_read());
        let owed: Vec<PathBuf> = owed
            .into_iter()
            .filter(|rel| !rel.is_external())
            .map(|rel| self.root.join(rel.to_path_buf()))
            .filter(|abs| abs.is_file())
            .collect();
        if owed.is_empty() {
            return Ok(());
        }
        let embedded = std::sync::atomic::AtomicUsize::new(0);
        let reporter = crate::embed_progress::EmbedReporter::begin(self.cache_dir(), owed.len(), &embedded);
        // The scan before this pass left the process above its footprint ceiling; the batches gate on
        // growth over that, so none waits out the gate for memory it did not allocate.
        let _floor = crate::footprint_floor::FloorGuard::measure(&self.pools());
        let pass_started = std::time::Instant::now();
        let batches = owed.len().div_ceil(batch_documents.max(1));
        tracing::info!(
            owed = owed.len(),
            batches,
            batch_documents,
            "embedding catch-up: started"
        );
        for (index, batch) in owed.chunks(batch_documents.max(1)).enumerate() {
            let batch_started = std::time::Instant::now();
            scan_batch(batch.to_vec())?;
            let still_owed: std::collections::HashSet<PathBuf> =
                crate::embed_progress::owed_doc_paths(&self.store_read())
                    .into_iter()
                    .map(|rel| self.root.join(rel.to_path_buf()))
                    .collect();
            let done = settled_documents(&owed, &still_owed);
            embedded.store(done, Ordering::Relaxed);
            reporter.report();
            after_batch(done);
            tracing::info!(
                phase = "embedding",
                batch = index + 1,
                batches,
                batch_documents = batch.len(),
                owed_remaining = remaining_documents(owed.len(), done),
                batch_ms = u64::try_from(batch_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                elapsed_s = pass_started.elapsed().as_secs(),
                "embedding catch-up: batch done"
            );
        }
        tracing::info!(
            owed = owed.len(),
            elapsed_s = pass_started.elapsed().as_secs(),
            "embedding catch-up: batches done"
        );
        Ok(())
    }

    /// The scan itself, under the store write lock.
    fn scan_into_store(
        &self,
        scoped_paths: Option<Vec<PathBuf>>,
        embed: EmbedMode,
        named: bool,
    ) -> Result<(ScanReport, RescanPaths), ScanError> {
        let Some(mut store) = self.store_write() else {
            return Err(ScanError::IndexFault(
                "a daemon-hosted workspace scans through the daemon's pool, not in this process".to_string(),
            ));
        };
        // The pass, its workers and its extraction bridge read the engine's pools and memory probe
        // through this scope (ADR-0050 decision 7). ~keep
        let pools = self.pools();
        let _pools = crate::engine::pools::enter(&pools);
        // The store may have been opened via `Store::open_read_only` (the CLI / MCP query path),
        // which never creates `view_dir` on disk. On a workspace's first-ever scan that directory
        // is still missing here, and `flush()` would fail with ENOENT writing `index.msgpack.tmp`.
        // ~keep
        store.ensure_dirs()?;
        let mut observer = RescanPaths::default();
        let cancel = crate::scanner::ScanCancel::new();
        // A full Inline pass loads the embedding engine; release it once the pass is over (incremental
        // watcher batches keep it warm for the searches that follow an edit).
        #[cfg(feature = "intelligence")]
        let _embed_pass =
            (matches!(embed, EmbedMode::Inline) && scoped_paths.is_none()).then(crate::embeddings::begin_embed_pass);
        let (root, config) = (&self.root, &self.config);
        let events = self.events();
        let retrieval = self.scan_retrieval(&store);
        let report = if let Some(paths) = scoped_paths {
            let scan = if named {
                crate::scanner::scan_named_paths_with_observer_with_sink
            } else {
                crate::scanner::scan_paths_with_observer_with_sink
            };
            scan(
                &events,
                root,
                &mut store,
                config,
                &paths,
                embed,
                &cancel,
                &mut observer,
                retrieval.clone(),
            )
        } else {
            crate::scanner::scan_with_observer_with_sink(
                &events,
                root,
                &mut store,
                config,
                crate::scanner::ScanSource::WorkingTree,
                embed,
                &cancel,
                &mut observer,
                retrieval,
            )
        };
        report.map(|report| (report, observer))
    }

    /// The retrieval stack a scan into `store` embeds through: this workspace's, asked for the
    /// store's `semantic` component and bound to the host's vector store when it has one.
    #[allow(
        clippy::let_and_return,
        reason = "each feature set rebinds `retrieval` by its own cfg arm"
    )]
    #[cfg_attr(
        not(all(feature = "intelligence", feature = "code-search")),
        allow(
            unused_variables,
            reason = "only a build with the semantic lane asks the store for its embedder"
        )
    )]
    pub(super) fn scan_retrieval(&self, store: &Store) -> crate::scan_retrieval::Retrieval {
        #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
        let retrieval = self.retrieval();
        // The scan embeds through the installed `semantic` component when one backs this store
        // (ADR-0063, #857); a failed batch falls back to the in-process model.
        #[cfg(all(feature = "intelligence", feature = "code-search"))]
        let retrieval = retrieval.asking_component(store.embedder().cloned());
        // A workspace whose host owns the vector store writes its rows there, not in this build's
        // LanceDB store: without this the scan would write locally while every search read the
        // helper, an answer with no rows (ADR-0065). Binding the backend also rewires the retrieval
        // kept for the searches that follow, so reads and the next pass agree.
        #[cfg(any(
            feature = "memory",
            feature = "code-search",
            all(feature = "documents", feature = "intelligence")
        ))]
        let retrieval = match self.host_vector_backend() {
            Some(host) => {
                let retrieval = retrieval.backend(host);
                self.set_retrieval(retrieval.clone());
                retrieval
            }
            None => retrieval,
        };
        #[cfg(not(any(feature = "memory", feature = "documents", feature = "code-search")))]
        let retrieval = crate::retrieval_wiring::backend();
        retrieval
    }

    /// Serve `store`, which another process (the daemon's pool writer) just rewrote the file map of,
    /// and derive the in-RAM map from the current one ([`MapCache::refreshed`]: only the paths the
    /// scan changed are re-projected, and unchanged outlines stay decoded). Returns the map when one
    /// was published, so the caller can warm its term index.
    ///
    /// Swaps BOTH the store and the map. The writer just rewrote `index.msgpack`, so this workspace's
    /// in-memory [`crate::store::Index`] is stale: map-reading operations would pick up a new map, but
    /// store-reading ones (`index_status`'s `file_count`, the corpus size) read `store.index` directly
    /// and would report the pre-scan (often empty) index forever.
    #[cfg_attr(
        not(all(feature = "comms", any(unix, windows))),
        allow(
            dead_code,
            reason = "only a daemon-hosted workspace serves a store another process wrote"
        )
    )]
    pub fn publish_store(&self, store: Store) -> Option<Arc<MapCache>> {
        let _span = crate::spans::op("publish_store", &self.root).entered();
        let current = self.cache.load_full();
        let cache = current.refreshed(&store, self.outlines());
        self.replace_store(store);
        let published = cache.map(|cache| {
            let cache = Arc::new(cache);
            self.cache.store(Arc::clone(&cache));
            cache
        });
        self.note_index_changed();
        published
    }

    /// [`publish_store`](Self::publish_store) only when `store` maps the workspace differently from
    /// the map served now; `None` when it does not, and nothing is replaced or bumped.
    #[cfg(all(feature = "comms", any(unix, windows)))]
    pub fn publish_store_if_changed(&self, store: Store) -> Option<Arc<MapCache>> {
        let _span = crate::spans::op("publish_store_if_changed", &self.root).entered();
        let cache = Arc::new(self.cache.load_full().refreshed(&store, self.outlines())?);
        self.replace_store(store);
        self.cache.store(Arc::clone(&cache));
        self.note_index_changed();
        Some(cache)
    }

    /// The deferred in-RAM map preload of a workspace opened with its map warming
    /// ([`Workspace::wait_for_warm`]): build the map from every indexed blob, publish it, open the
    /// warm gate every map-reading call waits on, then build the map's term index so the first
    /// `code_symbols` lookup after boot is as fast as every later one.
    ///
    /// The gate opens however the build ends: a panic in it leaves the placeholder map served and the
    /// waiters released, never blocked for the whole wait cap.
    pub fn warm(&self) {
        let _span = crate::spans::op("warm", &self.root).entered();
        struct OpenGate<'a>(&'a Workspace);
        impl Drop for OpenGate<'_> {
            fn drop(&mut self) {
                self.0.finish_warm();
            }
        }
        let started = std::time::Instant::now();
        let gate = OpenGate(self);
        let cache = {
            let store = self.store_read();
            MapCache::build(&store, self.outlines())
        };
        let files = cache.len();
        let cache = Arc::new(cache);
        self.cache.store(Arc::clone(&cache));
        self.cache_generation.fetch_add(1, Ordering::Relaxed);
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.cache_warm_ms.store(elapsed_ms, Ordering::Relaxed);
        drop(gate);
        tracing::info!(files, elapsed_ms, "in-RAM code map warm complete");
        cache.terms();
    }

    /// Sweep the machine-global blob store against this workspace's referenced blobs. `None` when
    /// the blob cache is shared across git worktrees, whose other checkouts this workspace cannot
    /// see the references of.
    ///
    /// Uses the UNLOCKED `store_gc` primitives (`collect_referenced_hashes` + `gc_blobs`) under the
    /// store read lock — NEVER `store_gc::run_gc`, which re-acquires the `.basemind/.lock` flock the
    /// process serving this workspace already holds (that would deadlock). The read lock blocks the
    /// only in-process writer ([`rescan`](Self::rescan)) for the mark and sweep.
    pub fn gc_blobs(&self) -> Result<Option<crate::store_gc::GcReport>, EngineError> {
        let _op = crate::spans::op("gc_blobs", &self.root).entered();
        let _span = crate::spans::gc().entered();
        let store = self.store_read();
        if store.blobs_shared {
            return Ok(None);
        }
        let referenced = crate::store_gc::collect_referenced_hashes(&store.basemind_dir)
            .map_err(|error| EngineError::internal(error.to_string()))?;
        crate::store_gc::gc_blobs(&referenced)
            .map(Some)
            .map_err(|error| EngineError::internal(error.to_string()))
    }
}

/// Normalize and validate `raw` rescan targets against `root`, returning absolute paths.
///
/// A target that no longer exists on disk is kept only when the index still knows it (or, for a
/// deleted directory, anything under it): rescanning a deleted file is how its entry is pruned. One
/// that is neither on disk nor indexed has nothing to rescan and is left out, so naming only such
/// paths yields an empty list, which a caller must treat as a no-op and never as "scan everything".
/// Every other problem is collected into one message so the caller fixes them in a single pass.
///
/// The index is read as the workspace rooted at `root` is stored by default; a workspace opened under a
/// host-supplied identity keeps its index elsewhere and must use [`resolve_rescan_paths_in`].
pub fn resolve_rescan_paths(root: &Path, raw: &[String]) -> Result<Vec<PathBuf>, String> {
    resolve_rescan_paths_in(root, &crate::workspace_id::StoreIdentity::from_root(root), raw)
}

/// [`resolve_rescan_paths`] for the workspace stored under `identity`: a path that is gone from disk is
/// judged against that workspace's own index. Reading another identity's index (the default one derived
/// from `root`) finds none, so every deleted path read as never indexed and was dropped from the rescan,
/// leaving its removal to the watcher.
///
/// An index that cannot be read says nothing about a path, so a missing path is kept then: a rescan of
/// a path that turns out not to be indexed is a no-op, while a dropped one is never pruned.
pub fn resolve_rescan_paths_in(
    root: &Path,
    identity: &crate::workspace_id::StoreIdentity,
    raw: &[String],
) -> Result<Vec<PathBuf>, String> {
    let mut resolved = Vec::with_capacity(raw.len());
    let mut problems = Vec::new();
    let mut indexed = IndexedPaths::new(root, identity);
    for spelling in raw {
        let Some(rel) = normalize_query_path(spelling, root) else {
            problems.push(format!(
                "`{}` is outside the repository root or names the root itself (pass no path to rescan \
                 everything)",
                crate::quote::excerpt(spelling)
            ));
            continue;
        };
        let abs = root.join(&rel);
        // ~keep An absolute path outside the repo is only ever a `scan.extra_roots` file, which lives
        // ~keep in the index under its absolute key; anything else outside the root is not a target.
        let external = is_external_key(rel.as_bytes());
        if (external || !abs.exists()) && !indexed.holds(&rel, external) {
            if external {
                problems.push(format!(
                    "`{}` is outside the repository and not an indexed extra root",
                    crate::quote::excerpt(spelling)
                ));
            }
            // Missing and never indexed: there is nothing to prune and nothing to add, as when a
            // file created and deleted again between two edits is named.
            continue;
        }
        resolved.push(abs);
    }
    if problems.is_empty() {
        return Ok(resolved);
    }
    // A caller can pass thousands of paths; list a few problems and count the rest, so the
    // refusal stays an answer rather than a copy of the request.
    const LISTED_PROBLEMS: usize = 5;
    let omitted = problems.len().saturating_sub(LISTED_PROBLEMS);
    let mut listed = problems;
    if omitted > 0 {
        listed.truncate(LISTED_PROBLEMS);
        listed.push(format!("and {omitted} more"));
    }
    Err(format!("invalid rescan path(s):\n  {}", listed.join("\n  ")))
}

/// The working-view index of one workspace, loaded once and only when a path is missing from disk.
struct IndexedPaths<'a> {
    root: &'a Path,
    identity: &'a crate::workspace_id::StoreIdentity,
    /// `None` until loaded; `Some(None)` when the index could not be read.
    loaded: Option<Option<crate::store::Index>>,
}

impl<'a> IndexedPaths<'a> {
    fn new(root: &'a Path, identity: &'a crate::workspace_id::StoreIdentity) -> Self {
        Self {
            root,
            identity,
            loaded: None,
        }
    }

    /// Whether the index holds `rel` (a file) or anything beneath it (a directory). An unreadable
    /// index holds every internal path (the caller keeps one it cannot judge) but never an external
    /// one: membership of an `extra_roots` key must be confirmed, or the path is refused.
    fn holds(&mut self, rel: &str, external: bool) -> bool {
        let (root, identity) = (self.root, self.identity);
        let loaded = self.loaded.get_or_insert_with(|| {
            match Store::open_read_only_no_index_with_identity(root, crate::store::VIEW_WORKING, identity.clone()) {
                Ok(store) => Some(store.index),
                Err(error) => {
                    tracing::warn!(%error, "rescan: the index could not be read; keeping the missing paths named");
                    None
                }
            }
        });
        let Some(index) = loaded else {
            return !external;
        };
        if index.files.contains_key(&RelPath::from(rel)) {
            return true;
        }
        let prefix = format!("{rel}/");
        index
            .files
            .keys()
            .any(|key| key.as_str().is_some_and(|key| key.starts_with(&prefix)))
    }
}

/// How many of the `owed` documents the store no longer lists in `still_owed`: the ones a batch
/// settled, not the ones it merely visited (a scan may defer a document past its budget).
#[cfg(feature = "documents")]
fn settled_documents(owed: &[PathBuf], still_owed: &std::collections::HashSet<PathBuf>) -> usize {
    owed.iter().filter(|path| !still_owed.contains(*path)).count()
}

#[cfg(test)]
#[path = "scan_resolve_paths_tests.rs"]
mod resolve_paths_tests;

#[cfg(all(test, feature = "documents"))]
#[path = "scan_resume_tests.rs"]
mod resume_tests;

#[cfg(all(test, feature = "code-search", feature = "documents", feature = "intelligence"))]
#[path = "vector_seam_tests.rs"]
mod seam_tests;

/// How many of the `total` owed documents the pass has yet to settle after `done` have.
#[cfg(feature = "documents")]
pub(crate) fn remaining_documents(total: usize, done: usize) -> usize {
    total.saturating_sub(done)
}
