//! Indexing a git revision into the view `change_impact` reads its base side from, for a host
//! with no work tree to scan (a bare mirror) and no CLI to run `basemind scan --rev` through.

use std::time::Duration;

use crate::engine::error::EngineError;
use crate::engine::workspace::Workspace;
use crate::scanner::{EmbedMode, NullObserver, ScanCancel, ScanReport, ScanSource};
use crate::store::{LockHolder, SharedLock, Store, StoreError, view_name_for_rev};
use crate::store_lock_backend::{WorkspaceLock, WorkspaceLockGuard};

/// The workspace lock of a store opened beside one this process already holds: the writer lock of a
/// workspace is one per cache directory, taken when the workspace opened its own store, so a second
/// store of the same workspace has nothing left to take.
struct HeldByThisProcess;

struct Held;

impl WorkspaceLockGuard for Held {}

impl WorkspaceLock for HeldByThisProcess {
    fn acquire(
        &self,
        _basemind_dir: &std::path::Path,
        _holder: LockHolder,
        _wait: Option<Duration>,
    ) -> Result<Box<dyn WorkspaceLockGuard>, StoreError> {
        Ok(Box::new(Held))
    }
}

/// The length of the commit prefix a revision view is named by (`rev-<sha7>`).
const SHORT_SHA_LEN: usize = 7;

impl Workspace {
    /// Index the git revision `rev` (a sha, a ref or any expression git resolves) into the view
    /// [`change_impact`](Self::change_impact) reads the base side of a range from, and return the
    /// scan's report. The same pass as `basemind scan --rev <rev>`: the commit's blobs are read from
    /// the object database, so no work tree is needed.
    ///
    /// The pass is [`EmbedMode::Deferred`]: it queues no embedding work of its own, because
    /// `change_impact` reads only the code map of the view and a model load (or its download) would be
    /// paid for nothing. Vectors an earlier inline pass of the same revision still owes may be written
    /// by it. `basemind scan --rev` embeds inline; a revision view indexed here is not served by
    /// semantic search until a scan of it embeds.
    ///
    /// Holds the store write lock for the duration of the scan; reads block while it runs.
    ///
    /// # Errors
    ///
    /// [`EngineError::Unavailable`] when the workspace is read-only, hosted by a daemon, or not
    /// inside a git repository; [`EngineError::InvalidArgument`] when `rev` does not resolve.
    pub fn index_revision(&self, rev: &str) -> Result<ScanReport, EngineError> {
        if self.read_only {
            return Err(EngineError::unavailable(
                "`index_revision`: this workspace is read-only: another process holds the write lock for this \
                 repo, so it owns the index. Index the revision from the lock-holding process.",
            ));
        }
        let repo = self.repo.clone().ok_or_else(|| {
            EngineError::unavailable(
                "`index_revision`: this workspace is not inside a git repository, so a revision cannot be indexed.",
            )
        })?;
        let sha = repo.resolve_rev(rev).map_err(|error| {
            EngineError::invalid_argument(format!(
                "`index_revision`: revision `{rev}` cannot be resolved ({error})"
            ))
        })?;
        let view = view_name_for_rev(&sha[..SHORT_SHA_LEN.min(sha.len())]);
        let _span = crate::spans::op_in_view_of("index_revision", &self.identity.workspace, &view).entered();
        // Held for the whole pass, and dropped after the revision store below: it keeps a rescan of
        // the working view and a second revision scan out of the group index this one writes, as the
        // writer lock does between processes.
        let Some(_working) = self.store_write() else {
            return Err(EngineError::unavailable(
                "`index_revision`: a daemon-hosted workspace indexes through the daemon's pool, not in this \
                 process.",
            ));
        };
        let mut store = Store::open_with_lock(
            &self.root,
            &view,
            LockHolder::Scan,
            self.identity.clone(),
            SharedLock::new(HeldByThisProcess),
        )
        .map_err(|error| super::error::store_error(&error).in_context("index_revision"))?;
        let pools = self.pools();
        let _pools = crate::engine::pools::enter(&pools);
        let retrieval = self.scan_retrieval(&store);
        crate::scanner::scan_with_observer_with_sink(
            &self.events(),
            &self.root,
            &mut store,
            &self.config,
            ScanSource::Rev { repo, sha },
            EmbedMode::Deferred,
            &ScanCancel::new(),
            &mut NullObserver,
            retrieval,
        )
        .map_err(|error| super::error::scan_error(&error).in_context("index_revision"))
    }
}
