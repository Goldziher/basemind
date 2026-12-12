//! The component refresh: re-resolve named files without re-extracting the tree.
//!
//! Split out of `workspace_pool.rs` (at the module-size cap) as a child module, so it keeps the
//! pool's private seams: the store lock, the eviction bookkeeping and the host's hosted stacks.
//!
//! A component installed after a scan fell back changes which engine answers without changing a
//! byte or `RESOLVE_EPOCH`, so the content-addressed resolve cache cannot see it. The pass here
//! drops exactly the facts it will recompute — under the store guard, immediately before the pass,
//! so a hosted read never sees a hole a queued refresh left — and then runs the resolve lane over
//! those paths: no walk, no re-extraction.

use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use super::*;

impl WorkspacePool {
    /// Re-resolve `paths` without re-extracting the tree: the refresh a component install owes,
    /// whose new engine the content-addressed resolve cache cannot see.
    ///
    /// A cached facts blob that cannot be dropped fails the refresh: the pass would read the facts
    /// the previous engine computed and reporting that as a success would be a lie.
    ///
    /// Returns the stats and whether the pass was incomplete (cancelled, or stopped at the footprint
    /// ceiling), as [`WorkspacePool::rescan_as`] does.
    pub fn refresh_resolution(
        &self,
        target: impl Into<WorkspaceTarget>,
        paths: &[PathBuf],
        cancel: &ScanCancel,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        let target = target.into();
        // The blob sweep must not reap what this pass writes, exactly as for any other scan. ~keep
        let _scanning = self.blob_gc.scanning();
        let entry = self.get_or_open(&target)?;
        entry.touch();
        let key = entry.key().to_owned();
        let busy_guard = entry.begin_busy();
        let outcome = {
            let config = entry.config();
            // Resolved before the store lock: a host that has to start its helper must not hold the
            // writer while it does.
            #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
            let retrieval = crate::retrieval_wiring::backend_for(&entry.root, &entry.identity.group);
            #[cfg(not(any(feature = "memory", feature = "documents", feature = "code-search")))]
            let retrieval = crate::retrieval_wiring::backend();
            let mut store = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
            match forget_paths(&store, &entry.root, paths) {
                Ok(()) => {
                    let scanned = scanner::scan_paths_forcing_resolve_with_sink(
                        &self.events,
                        &entry.root,
                        &mut store,
                        &config,
                        paths,
                        EmbedMode::Deferred,
                        cancel,
                        &mut scanner::NullObserver,
                        retrieval,
                    );
                    // Before the scan's error propagates, as in `scan_entry`: a poisoned handle fails
                    // every later commit for the life of the daemon. ~keep
                    self.recover_poisoned_index(&entry, &mut store);
                    match scanned {
                        Ok(report) => {
                            if report.stats.displaced_artifacts() || std::mem::take(&mut store.reset_stale_schema) {
                                self.notify_cleanup();
                            }
                            // A pass that stopped at the footprint ceiling is as incomplete as a
                            // cancelled one: the caller must not present it as finished. ~keep
                            Ok((report.stats, report.cancelled || report.cap_hit))
                        }
                        Err(error) => Err(error.into()),
                    }
                }
                Err(error) => Err(error.into()),
            }
        };
        // The pass ran, or it failed at the drop: either way the entry is retired when the pass
        // flagged it, whether or not it returned an error — a revoked handle left hot would answer
        // `Busy` until the next scan. ~keep
        if entry.evict_after_scan.swap(false, std::sync::atomic::Ordering::AcqRel) {
            drop(busy_guard);
            drop(entry);
            self.evict_and_report(&key);
        } else if outcome.is_ok()
            && let Some(hosted) = self.hosted()
        {
            // Resolution rows moved under the hosted read stack: advance the generation its import
            // graph, symbol-id cache and cursors are keyed by, or a session keeps serving the edges
            // of the engine that fell back. ~keep
            hosted.index_changed(&key);
        }
        outcome
    }
}

/// Drop the cached resolution facts of the named paths.
///
/// A path the index does not hold (removed, or never indexed) has no facts to drop. A blob that is
/// present but cannot be removed is an error, and is logged with the hash it names: see
/// [`Store::forget_resolved`].
fn forget_paths(store: &Store, root: &Path, paths: &[PathBuf]) -> Result<(), store::StoreError> {
    for path in paths {
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel = file_map_key(rel);
        let Some(entry) = store.lookup(&rel) else {
            continue;
        };
        let hash = entry.hash_hex.clone();
        if let Err(error) = store.forget_resolved(&hash) {
            tracing::warn!(%error, path = %path.display(), hash, "component refresh: could not drop the cached facts");
            return Err(error);
        }
    }
    Ok(())
}

/// `rel` as a file-map key: the index stores forward slashes on every platform.
fn file_map_key(rel: &Path) -> String {
    let lossy = rel.to_string_lossy();
    #[cfg(windows)]
    {
        lossy.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        lossy.into_owned()
    }
}
