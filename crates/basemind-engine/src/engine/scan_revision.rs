//! Indexing a git revision into the view `change_impact` reads its base side from, for a host
//! with no work tree to scan (a bare mirror) and no CLI to run `basemind scan --rev` through.

use std::time::Duration;

use crate::engine::error::EngineError;
use crate::engine::workspace::Workspace;
use crate::scanner::{EmbedMode, NullObserver, ScanCancel, ScanError, ScanReport, ScanSource};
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
        self.index_revision_with_cancel(rev, &ScanCancel::new())
    }

    /// Index a revision with cooperative cancellation during inventory and scanning.
    ///
    /// The scanner checks cancellation between files and at progress callbacks during the native
    /// Tree-sitter parse. Later extraction work can finish before the next check. Once the stale-file
    /// purge starts, the scan finishes publication and returns its actual outcome.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::index_revision`], or [`EngineError::Cancelled`]
    /// if the caller cancels before publication starts.
    pub fn index_revision_with_cancel(&self, rev: &str, cancel: &ScanCancel) -> Result<ScanReport, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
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
        let Some(_working) = self.store_write_with_cancel(cancel)? else {
            return Err(EngineError::unavailable(
                "`index_revision`: a daemon-hosted workspace indexes through the daemon's pool, not in this \
                 process.",
            ));
        };
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let mut store = Store::open_revision_with_lock(
            &self.root,
            &view,
            self.identity.clone(),
            SharedLock::new(HeldByThisProcess),
            &sha,
        )
        .map_err(|error| super::error::store_error(&error).in_context("index_revision"))?;
        let pools = self.pools();
        let _pools = crate::engine::pools::enter(&pools);
        let retrieval = self.scan_retrieval(&store);
        let report = crate::scanner::scan_with_observer_with_sink(
            &self.events(),
            &self.root,
            &mut store,
            &self.config,
            ScanSource::Rev { repo, sha },
            EmbedMode::Deferred,
            cancel,
            &mut NullObserver,
            retrieval,
        );
        revision_outcome(report, cancel)
    }
}

fn revision_outcome(
    result: Result<ScanReport, ScanError>,
    caller_cancel: &ScanCancel,
) -> Result<ScanReport, EngineError> {
    let report = result.map_err(|error| super::error::scan_error(&error).in_context("index_revision"))?;
    if report.cancelled && caller_cancel.is_cancelled() {
        Err(EngineError::Cancelled)
    } else {
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ConfigSource, Engine, EngineConfig, WorkspaceSpec};
    use crate::engine::rev_source::tests::{commit, empty_repo};

    #[test]
    fn a_cancelled_parse_leaves_no_file_result_blob_or_rows() {
        use crate::config::ConfigV1;
        use crate::engine::pools::{self, EnginePools};
        use crate::index::view::IndexView;
        use crate::lang::{install_cancellation_witness, take_cancellation_witness};
        use crate::scanner::{CollectObserver, EmbedMode, ScanSource, scan_with_observer};
        use crate::store::{Store, VIEW_WORKING, init_isolated_cache};
        use std::sync::Arc;

        init_isolated_cache();
        let repo = tempfile::tempdir().expect("repo");
        let root = repo.path();
        let status = crate::testing::git_command()
            .args(["init", "--quiet"])
            .current_dir(root)
            .status()
            .expect("init");
        assert!(status.success());
        let source: String = (0..256).map(|i| format!("fn interrupted_{i}() {{}}\n")).collect();
        std::fs::write(root.join("interrupted.rs"), &source).expect("source");
        let hash = crate::hashing::hex(&crate::hashing::hash_bytes(source.as_bytes()));
        let engine_pools = Arc::new(EnginePools::new(Some(1), None, None, None, Default::default()));
        let pool = engine_pools.scan_pool(1).expect("scan pool");
        let _entered = pools::enter(&engine_pools);
        let mut store = Store::open(root, VIEW_WORKING).expect("store");
        let config = ConfigV1::with_defaults();
        let cancel = ScanCancel::new();
        let mut observer = CollectObserver::new();
        pool.install(|| install_cancellation_witness(cancel.clone(), source.len()));
        let report = scan_with_observer(
            root,
            &mut store,
            &config,
            ScanSource::WorkingTree,
            EmbedMode::Deferred,
            &cancel,
            &mut observer,
            crate::scan_retrieval::Retrieval::none(),
        );
        let byte = pool
            .install(take_cancellation_witness)
            .expect("the scan reached the file's active parser");
        assert!((1..source.len()).contains(&byte));
        assert!(report.expect("scan reports cancellation").cancelled);
        assert!(observer.results().is_empty());
        assert!(store.lookup("interrupted.rs").is_none());
        assert!(store.read_l1_by_hex(&hash).expect("blob check").is_none());
        assert!(store.index_view().expect("index").symbols_index_is_empty());
    }

    fn fixture() -> (tempfile::TempDir, Workspace) {
        let repo = empty_repo();
        commit(repo.path(), &[("lib.rs", b"fn fixture() {}\n")], "first");
        let config = crate::config::engine::current();
        let engine = Engine::new(EngineConfig::clone(&config)).expect("engine");
        let spec = WorkspaceSpec::path(repo.path())
            .view("revision-inventory-test")
            .config(ConfigSource::Explicit(std::sync::Arc::new(
                crate::config::Config::with_defaults(),
            )));
        let ws = Workspace::open(&engine, spec).expect("workspace");
        (repo, ws)
    }

    fn revision_writer(ws: &Workspace, view: &str, sha: &str) -> Store {
        Store::open_revision_with_lock(
            ws.root(),
            view,
            ws.identity.clone(),
            SharedLock::new(HeldByThisProcess),
            sha,
        )
        .expect("open the qualified revision view")
    }

    #[test]
    fn a_cancelled_revision_can_be_indexed_with_a_fresh_token() {
        let (_repo, ws) = fixture();
        let cancel = ScanCancel::new();
        cancel.cancel();
        assert!(matches!(
            ws.index_revision_with_cancel("HEAD", &cancel),
            Err(EngineError::Cancelled)
        ));
        let fresh = ScanCancel::new();
        let report = ws
            .index_revision_with_cancel("HEAD", &fresh)
            .expect("index the revision");
        assert_eq!(report.stats.scanned, 1);
        assert!(!report.cancelled);
    }

    #[test]
    fn a_running_revision_stops_before_reading_the_second_header() {
        let (repo, ws) = fixture();
        commit(repo.path(), &[("z.rs", b"fn second() {}\n")], "second file");
        let sha = crate::git::Repo::discover(repo.path())
            .unwrap()
            .resolve_rev("HEAD")
            .unwrap();
        let view = view_name_for_rev(&sha[..SHORT_SHA_LEN]);
        let cancel = ScanCancel::new();
        let (result, lookups, appended) =
            crate::git::cancel_after_first_header(&cancel, || ws.index_revision_with_cancel("HEAD", &cancel));
        assert!(cancel.is_cancelled(), "the first header must trip the caller's token");
        assert!(matches!(result, Err(EngineError::Cancelled)));
        assert_eq!(lookups, 1, "the second header must not be read");
        assert_eq!(appended.len(), 1);
        assert_eq!(appended[0].path.as_str(), Some("lib.rs"));

        assert!(matches!(
            Store::open_held_view(ws.root(), &view, ws.identity.clone()),
            Err(StoreError::ViewNotScanned { .. })
        ));

        let retry = ws.index_revision("HEAD").expect("retry the cancelled revision");
        assert_eq!(retry.stats.scanned, 2);
        assert!(!retry.cancelled);
    }

    #[test]
    fn a_qualified_flush_restores_its_fence_after_a_marker_write_failure() {
        let (_repo, ws) = fixture();
        let repo = std::sync::Arc::new(crate::git::Repo::discover(ws.root()).unwrap());
        let sha = repo.resolve_rev("HEAD").unwrap();
        let view = view_name_for_rev(&sha[..SHORT_SHA_LEN]);
        let mut store = revision_writer(&ws, &view, &sha);
        crate::scanner::scan(
            ws.root(),
            &mut store,
            ws.config(),
            ScanSource::Rev { repo, sha },
            EmbedMode::Deferred,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("publish the qualified revision");
        let snapshot = store.revision_snapshot.expect("completed snapshot");
        let view_dir = store.view_dir.clone();
        let manifest = view_dir.join(crate::store::INDEX_FILE);
        let marker = view_dir.join("revision-in-progress");
        let before = std::fs::read(&manifest).unwrap();
        assert!(!marker.exists());

        let held = view_dir.with_extension("held-for-marker-fault");
        std::fs::rename(&view_dir, &held).unwrap();
        std::fs::write(&view_dir, b"blocks marker creation").unwrap();
        let failed = store.flush();
        std::fs::remove_file(&view_dir).unwrap();
        std::fs::rename(&held, &view_dir).unwrap();

        assert!(matches!(failed, Err(StoreError::Io { path, .. }) if path == marker));
        assert_eq!(std::fs::read(&manifest).unwrap(), before);
        assert!(store.revision_snapshot == Some(snapshot));
        store.flush().expect("fence the retry before writing the map");
        assert!(marker.is_file());
        assert!(store.revision_snapshot.is_none());

        // A publication can unlink the marker and then fail to sync the directory. ~keep
        std::fs::remove_file(&marker).unwrap();
        store.flush().expect("restore a missing fence even without a snapshot");
        assert!(marker.is_file());
    }

    #[test]
    fn a_cancelled_revision_stops_while_waiting_for_a_writer() {
        let (_repo, ws) = fixture();
        let guard = ws.store_write().expect("local writer");
        let cancel = ScanCancel::new();
        std::thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            let (workspace, token) = (&ws, &cancel);
            scope.spawn(move || send.send(workspace.index_revision_with_cancel("HEAD", token)).unwrap());
            let before = receive.recv_timeout(Duration::from_millis(100));
            cancel.cancel();
            let after = receive.recv_timeout(Duration::from_secs(2));
            drop(guard);
            assert!(matches!(before, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            assert!(matches!(after, Ok(Err(EngineError::Cancelled))), "{after:?}");
        });
    }

    #[test]
    fn a_revision_with_a_colliding_view_cannot_replace_the_previous_stamp() {
        let (repo, ws) = fixture();
        ws.index_revision("HEAD").expect("first revision scan");
        let sha = crate::git::Repo::discover(repo.path())
            .unwrap()
            .resolve_rev("HEAD")
            .unwrap();
        let view = view_name_for_rev(&sha[..7]);
        let existing = format!(
            "{}{}",
            &sha[..7],
            if sha.ends_with('0') {
                "1".repeat(33)
            } else {
                "0".repeat(33)
            }
        );
        let mut store = revision_writer(&ws, &view, &sha);
        store
            .index
            .provenance
            .as_mut()
            .unwrap()
            .revision
            .as_mut()
            .unwrap()
            .commit = Some(existing.clone());
        store.flush().expect("persist prior full revision stamp");
        drop(store);
        let result = ws.index_revision("HEAD");
        assert!(result.is_err(), "the scan reused a colliding stamped view");
        let store = Store::open_held_view(ws.root(), &view, ws.identity.clone()).unwrap();
        assert_eq!(
            store
                .index
                .provenance
                .as_ref()
                .unwrap()
                .revision
                .as_ref()
                .unwrap()
                .commit
                .as_deref(),
            Some(existing.as_str())
        );
    }

    #[test]
    fn a_revision_with_a_colliding_owner_cannot_wipe_a_stale_file_map() {
        check_stale_file_map_collision(true);
    }

    #[test]
    fn a_stale_revision_without_an_owner_keeps_its_file_map() {
        check_stale_file_map_collision(false);
    }

    #[test]
    fn a_stale_read_only_revision_refuses_other_sources_without_recovery() {
        use crate::index::view::{IndexView, Part};

        let (repo, ws) = fixture();
        commit(
            repo.path(),
            &[(
                "lib.rs",
                b"pub trait Demo {}\npub struct Example;\nimpl Demo for Example {}\n",
            )],
            "indexed trait implementation",
        );
        let sha = crate::git::Repo::discover(repo.path())
            .unwrap()
            .resolve_rev("HEAD")
            .unwrap();
        let view = view_name_for_rev(&sha[..SHORT_SHA_LEN]);
        ws.index_revision("HEAD").expect("complete the original revision");
        let store = Store::open_held_view(ws.root(), &view, ws.identity.clone()).unwrap();
        let manifest = store.view_dir.join(crate::store::INDEX_FILE);
        let owner = store.view_dir.join("revision-owner");
        let mut stale = store.index.clone();
        stale.blob_layout = 0;
        let bytes = rmp_serde::to_vec_named(&stale).unwrap();
        std::fs::write(&manifest, &bytes).unwrap();
        let db = store.index_handle().expect("revision index handle");
        let rows = || {
            db.view()
                .prefix(Part::ImplementationsByPath, b"")
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let before = rows();
        assert!(!before.is_empty(), "the revision must have scoped rows to preserve");
        let generation = db.scan_generation().unwrap();
        let config = ws.config().clone();
        let identity = ws.identity.clone();
        drop(store);
        drop(ws);

        let root = repo.path();
        let mut deferred = Store::open(root, &view).unwrap();
        assert!(matches!(
            deferred.flush(),
            Err(StoreError::RevisionViewRequiresRevision { .. })
        ));
        assert_eq!(std::fs::read(&manifest).unwrap(), bytes);
        drop(deferred);
        for named in [false, true] {
            let mut reader = Store::open_read_only_with_identity(root, &view, identity.clone()).unwrap();
            assert!(!reader.holds_writer_lock());
            assert!(reader.index_db.is_none(), "stale map must require writer recovery");
            let error = if named {
                crate::scanner::scan_paths(
                    root,
                    &mut reader,
                    &config,
                    &[root.join("lib.rs")],
                    EmbedMode::Deferred,
                    crate::scan_retrieval::Retrieval::none(),
                )
            } else {
                crate::scanner::scan(
                    root,
                    &mut reader,
                    &config,
                    ScanSource::WorkingTree,
                    EmbedMode::Deferred,
                    crate::scan_retrieval::Retrieval::none(),
                )
            }
            .expect_err("refuse a working-tree source");
            assert!(error.to_string().contains("requires a revision scan"), "{error}");
            assert_eq!(std::fs::read(&manifest).unwrap(), bytes);
            assert_eq!(rows(), before);
            assert_eq!(db.scan_generation().unwrap(), generation);
        }

        let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
        let workspace = Workspace::open(&engine, WorkspaceSpec::path(root).view(&view)).unwrap();
        assert!(!workspace.store_read().holds_writer_lock());
        assert_eq!(std::fs::read(&manifest).unwrap(), bytes);
        assert_eq!(std::fs::read_to_string(owner).unwrap(), sha);
        assert_eq!(rows(), before);
        assert_eq!(db.scan_generation().unwrap(), generation);
    }

    #[test]
    fn a_revision_with_unowned_rows_and_no_file_map_refuses_recovery() {
        let (_repo, ws) = fixture();
        let sha = crate::git::Repo::discover(ws.root())
            .unwrap()
            .resolve_rev("HEAD")
            .unwrap();
        let view = view_name_for_rev(&sha[..SHORT_SHA_LEN]);
        ws.index_revision("HEAD").expect("complete the original revision");
        let store = Store::open_held_view(ws.root(), &view, ws.identity.clone()).unwrap();
        let manifest = store.view_dir.join(crate::store::INDEX_FILE);
        let owner = store.view_dir.join("revision-owner");
        let db = store.index_handle().expect("revision index handle");
        let generation = db.scan_generation().unwrap();
        assert!(generation > 0);
        drop(store);
        std::fs::remove_file(&manifest).unwrap();
        std::fs::remove_file(&owner).unwrap();

        let error = ws
            .index_revision("HEAD")
            .expect_err("unowned existing rows require inspection");
        assert!(error.to_string().contains("cached data of unknown revision"), "{error}");
        assert_eq!(db.scan_generation().unwrap(), generation);
        assert!(!manifest.exists());
        assert!(!owner.exists());
    }

    fn check_stale_file_map_collision(has_owner: bool) {
        let (_repo, ws) = fixture();
        let repo = crate::git::Repo::discover(ws.root()).unwrap();
        let sha = repo.resolve_rev("HEAD").unwrap();
        let view = view_name_for_rev(&sha[..7]);
        ws.index_revision("HEAD").expect("complete the original revision");
        let store = Store::open_held_view(ws.root(), &view, ws.identity.clone()).unwrap();
        let view_dir = store.view_dir.clone();
        let mut stale = store.index.clone();
        drop(store);

        let mut owner = sha;
        let last = owner.pop().unwrap();
        owner.push(if last == '0' { '1' } else { '0' });
        stale.provenance.as_mut().unwrap().revision.as_mut().unwrap().commit = Some(owner.clone());
        stale.blob_layout = 0;
        let manifest = view_dir.join(crate::store::INDEX_FILE);
        let bytes = rmp_serde::to_vec_named(&stale).unwrap();
        std::fs::write(&manifest, &bytes).unwrap();
        let owner_file = view_dir.join("revision-owner");
        if has_owner {
            std::fs::write(&owner_file, &owner).unwrap();
        } else {
            std::fs::remove_file(&owner_file).expect("simulate a legacy view without an owner marker");
        }
        assert!(matches!(
            crate::store::read_index(&view_dir),
            Err(StoreError::StaleBlobLayout { .. })
        ));

        let result = ws.index_revision("HEAD");
        assert!(result.is_err(), "accepted a stale file map without matching ownership");
        let error = result.unwrap_err();
        let persisted = std::fs::read(&manifest).expect("the colliding open must preserve the prior file map");
        assert!(persisted == bytes, "the colliding open altered the prior file map");
        if has_owner {
            assert!(
                error.to_string().contains(&format!("owned by revision {owner}")),
                "{error}"
            );
            assert_eq!(std::fs::read_to_string(&owner_file).unwrap(), owner);
        } else {
            assert!(matches!(error, EngineError::IndexUnavailable(_)), "{error}");
            assert!(
                error
                    .to_string()
                    .contains(&format!("cache clear --component views:{view}")),
                "{error}"
            );
            assert!(!owner_file.exists(), "a refused writer must not claim the view");
        }
    }

    #[test]
    fn a_fresh_unowned_revision_view_can_be_indexed() {
        let (_repo, ws) = fixture();
        let sha = crate::git::Repo::discover(ws.root())
            .unwrap()
            .resolve_rev("HEAD")
            .unwrap();
        let view = view_name_for_rev(&sha[..7]);
        let view_dir = ws.store_read().basemind_dir.join(crate::store::VIEWS_DIR).join(&view);
        std::fs::create_dir_all(&view_dir).expect("pre-create an empty view directory");
        assert!(crate::store::read_index(&view_dir).unwrap().is_none());
        let report = ws.index_revision("HEAD").expect("scan an unowned empty view");
        assert_eq!(report.stats.updated, 1);
        assert!(!report.cancelled);
        assert_eq!(std::fs::read_to_string(view_dir.join("revision-owner")).unwrap(), sha);
    }

    #[test]
    fn an_interrupted_first_revision_keeps_its_view_without_claiming_coverage() {
        struct CancelOnFile(ScanCancel);
        impl crate::scanner::ScanObserver for CancelOnFile {
            fn on_file(&mut self, _: crate::scanner::FileResult) {
                self.0.cancel();
            }
        }
        let (repo, ws) = fixture();
        let repo = std::sync::Arc::new(crate::git::Repo::discover(repo.path()).unwrap());
        let sha = repo.resolve_rev("HEAD").unwrap();
        let view = view_name_for_rev(&sha[..7]);
        let mut store = revision_writer(&ws, &view, &sha);
        let cancel = ScanCancel::new();
        let partial = crate::scanner::scan_with_observer(
            ws.root(),
            &mut store,
            ws.config(),
            ScanSource::Rev {
                repo: repo.clone(),
                sha: sha.clone(),
            },
            EmbedMode::Deferred,
            &cancel,
            &mut CancelOnFile(cancel.clone()),
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("cancel after the first written file");
        assert!(partial.cancelled);
        assert_eq!(partial.stats.updated, 1);
        assert!(store.index.provenance.is_none());
        assert!(store.lookup("lib.rs").is_some());
        drop(store);
        let mut reopened = revision_writer(&ws, &view, &sha);
        assert!(reopened.lookup("lib.rs").is_some());
        assert!(reopened.index.provenance.is_none());
        let mut collision = sha.clone();
        let last = collision.pop().unwrap();
        collision.push(if last == '0' { '1' } else { '0' });
        let error = crate::scanner::scan(
            ws.root(),
            &mut reopened,
            ws.config(),
            ScanSource::Rev {
                repo: repo.clone(),
                sha: collision,
            },
            EmbedMode::Deferred,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect_err("refuse a different full revision before resolving its objects");
        assert!(
            error.to_string().contains(&format!("owned by revision {sha}")),
            "{error}"
        );
        drop(reopened);
        let root = ws.root().to_path_buf();
        drop(ws);
        let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
        let partial_view = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
        assert!(crate::engine::rev_source::RevSource::of(&partial_view, "test").is_err());
        drop(partial_view);
        Workspace::open(&engine, WorkspaceSpec::path(&root))
            .unwrap()
            .index_revision("HEAD")
            .expect("retry the original revision");
        // Reopening checks the durable completion rather than the in-memory working index.
        let completed = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
        assert!(matches!(
            crate::engine::rev_source::RevSource::of(&completed, "test"),
            Ok(Some(_))
        ));
        let owner = completed.store_read().view_dir.join("revision-owner");
        drop(completed);
        std::fs::remove_file(owner).expect("simulate a completed legacy view");
        let legacy = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
        assert!(matches!(
            crate::engine::rev_source::RevSource::of(&legacy, "test"),
            Ok(Some(_))
        ));
    }

    #[test]
    fn a_cancelled_same_revision_rebuild_is_unavailable_until_it_finishes() {
        struct CancelOnFile(ScanCancel);
        impl crate::scanner::ScanObserver for CancelOnFile {
            fn on_file(&mut self, _: crate::scanner::FileResult) {
                self.0.cancel();
            }
        }

        let (_repo, ws) = fixture();
        let repo = std::sync::Arc::new(crate::git::Repo::discover(ws.root()).unwrap());
        let sha = repo.resolve_rev("HEAD").unwrap();
        let view = view_name_for_rev(&sha[..7]);
        ws.index_revision("HEAD").expect("complete the original revision");
        let store = Store::open_held_view(ws.root(), &view, ws.identity.clone()).unwrap();
        let view_dir = store.view_dir.clone();
        let mut ahead = store.index.clone();
        assert!(store.lookup("lib.rs").is_some());
        assert!(!store.rescan_owed());
        drop(store);
        ahead.generation += 1;
        std::fs::write(
            view_dir.join(crate::store::INDEX_FILE),
            rmp_serde::to_vec_named(&ahead).unwrap(),
        )
        .expect("simulate a file map ahead of its index");

        let mut store = revision_writer(&ws, &view, &sha);
        assert!(store.rescan_owed());
        assert!(store.lookup("lib.rs").is_none());
        let cancel = ScanCancel::new();
        let report = crate::scanner::scan_with_observer(
            ws.root(),
            &mut store,
            ws.config(),
            ScanSource::Rev { repo, sha: sha.clone() },
            EmbedMode::Deferred,
            &cancel,
            &mut CancelOnFile(cancel.clone()),
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("interrupt the rebuild after its first file");
        assert!(report.cancelled);
        assert_eq!(report.stats.updated, 1);
        let pending = crate::store::read_index(&view_dir).unwrap().unwrap();
        assert!(pending.rebuild_pending);
        assert_eq!(pending.provenance.unwrap().revision.unwrap().commit, Some(sha));
        let root = ws.root().to_path_buf();
        drop(store);
        drop(ws);

        let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
        let pending = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
        assert!(
            matches!(
                crate::engine::rev_source::RevSource::of(&pending, "test"),
                Err(EngineError::IndexUnavailable(_))
            ),
            "a historical stamp made a pending rebuild readable"
        );
        drop(pending);
        Workspace::open(&engine, WorkspaceSpec::path(&root))
            .unwrap()
            .index_revision("HEAD")
            .expect("finish rebuilding the same revision");
        let certified = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
        assert!(matches!(
            crate::engine::rev_source::RevSource::of(&certified, "test"),
            Ok(Some(_))
        ));
    }

    #[test]
    fn late_cancellation_keeps_a_revision_committed_after_purge_starts() {
        struct CancelOnPurge(ScanCancel);
        impl crate::scanner::ScanObserver for CancelOnPurge {
            fn on_file(&mut self, result: crate::scanner::FileResult) {
                if matches!(result.status, crate::scanner::FileStatus::Removed) {
                    assert_eq!(result.path, "stale.rs");
                    self.0.cancel();
                }
            }
        }

        let (_repo, ws) = fixture();
        ws.index_revision("HEAD").expect("complete the original revision");
        let repo = std::sync::Arc::new(crate::git::Repo::discover(ws.root()).unwrap());
        let sha = repo.resolve_rev("HEAD").unwrap();
        let view = view_name_for_rev(&sha[..7]);
        let mut store = revision_writer(&ws, &view, &sha);
        let stale = store.lookup("lib.rs").expect("indexed file").clone();
        store.upsert("stale.rs", stale);
        let cancel = ScanCancel::new();
        let result = crate::scanner::scan_with_observer(
            ws.root(),
            &mut store,
            ws.config(),
            ScanSource::Rev { repo, sha: sha.clone() },
            EmbedMode::Deferred,
            &cancel,
            &mut CancelOnPurge(cancel.clone()),
            crate::scan_retrieval::Retrieval::none(),
        );
        assert!(cancel.is_cancelled(), "the purge observer must trip the token");
        let report = revision_outcome(result, &cancel).expect("return the committed revision");
        assert!(!report.cancelled);
        assert_eq!(report.stats.removed, 1);
        assert_eq!(report.stats.scanned, 1);
        drop(store);
        let reopened = Store::open_held_view(ws.root(), &view, ws.identity.clone()).unwrap();
        assert_eq!(
            crate::scanner_source::certified_view_revision(&reopened).unwrap(),
            Some(sha.as_str())
        );
        assert!(reopened.lookup("lib.rs").is_some());
        assert!(reopened.lookup("stale.rs").is_none());
    }

    #[test]
    fn an_interrupted_reindex_does_not_certify_the_previous_completed_stamp() {
        struct CancelOnFile(ScanCancel);

        impl crate::scanner::ScanObserver for CancelOnFile {
            fn on_file(&mut self, _: crate::scanner::FileResult) {
                self.0.cancel();
            }
        }

        let (repo, ws) = fixture();
        commit(repo.path(), &[("z.rs", b"fn second() {}\n")], "second file");
        ws.index_revision("HEAD").expect("complete the original revision");
        let repo = std::sync::Arc::new(crate::git::Repo::discover(ws.root()).unwrap());
        let sha = repo.resolve_rev("HEAD").unwrap();
        let view = view_name_for_rev(&sha[..SHORT_SHA_LEN]);
        let original = Store::open_held_view(ws.root(), &view, ws.identity.clone()).unwrap();
        assert_eq!(
            crate::scanner_source::certified_view_revision(&original).unwrap(),
            Some(sha.as_str())
        );
        assert!(original.lookup("z.rs").is_some());
        drop(original);
        let mut config = (**ws.config()).clone();
        config.scan.include = vec!["lib.rs".to_owned()];
        let mut store = revision_writer(&ws, &view, &sha);
        let cancel = ScanCancel::new();
        let report = crate::scanner::scan_with_observer(
            ws.root(),
            &mut store,
            &config,
            ScanSource::Rev { repo, sha: sha.clone() },
            EmbedMode::Deferred,
            &cancel,
            &mut CancelOnFile(cancel.clone()),
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("cancel a normal reindex before its purge");
        assert!(report.cancelled);
        assert!(
            store.lookup("z.rs").is_some(),
            "cancellation preceded the narrowed view's purge"
        );
        assert!(!store.rescan_owed(), "the old stamp lacks a rebuild marker");
        drop(store);
        let root = ws.root().to_path_buf();
        drop(ws);

        let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
        let reader = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
        assert!(
            crate::scanner_source::certified_view_revision(&reader.store_read())
                .unwrap()
                .is_none()
        );
        let params = serde_json::from_str("{}").unwrap();
        assert!(matches!(
            reader.find_files(params),
            Err(EngineError::IndexUnavailable(_))
        ));
        Workspace::open(&engine, WorkspaceSpec::path(&root))
            .unwrap()
            .index_revision("HEAD")
            .expect("certify a successful retry");
        assert!(
            crate::scanner_source::certified_view_revision(&reader.store_read())
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            reader.find_files(serde_json::from_str("{}").unwrap()),
            Err(EngineError::IndexUnavailable(_))
        ));
        drop(reader);
        let reader = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
        assert_eq!(
            crate::scanner_source::certified_view_revision(&reader.store_read()).unwrap(),
            Some(sha.as_str())
        );
        assert!(reader.find_files(serde_json::from_str("{}").unwrap()).is_ok());
    }

    #[test]
    fn a_reserved_revision_view_refuses_other_scan_sources() {
        let (_repo, ws) = fixture();
        ws.index_revision("HEAD").expect("complete the owned revision");
        let repo = std::sync::Arc::new(crate::git::Repo::discover(ws.root()).unwrap());
        let sha = repo.resolve_rev("HEAD").unwrap();
        let view = view_name_for_rev(&sha[..7]);
        std::fs::write(ws.root().join("lib.rs"), "fn worktree_only() {}\n").unwrap();
        crate::engine::rev_source::tests::git(ws.root(), &["add", "lib.rs"]);
        let mut store = revision_writer(&ws, &view, &sha);
        let before = store.index.clone();
        for source in [
            ScanSource::WorkingTree,
            ScanSource::Staged(repo),
            ScanSource::Custom(std::sync::Arc::new(crate::source_tree::MemTreeSource::new([(
                "lib.rs",
                "fn custom_only() {}\n",
            )]))),
        ] {
            let result = crate::scanner::scan(
                ws.root(),
                &mut store,
                ws.config(),
                source,
                EmbedMode::Deferred,
                crate::scan_retrieval::Retrieval::none(),
            );
            assert!(result.is_err(), "a nonrevision scan was admitted");
            assert_eq!(store.index, before);
        }
        let incremental = crate::scanner::scan_paths(
            ws.root(),
            &mut store,
            ws.config(),
            &[ws.root().join("lib.rs")],
            EmbedMode::Deferred,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect_err("a named working-tree scan must refuse a revision view");
        assert!(incremental.to_string().contains("requires a revision scan"));
        assert_eq!(store.index, before);
        drop(store);
        let reopened = Store::open_held_view(ws.root(), &view, ws.identity.clone()).unwrap();

        assert_eq!(reopened.index, before);
    }

    #[test]
    fn an_annotated_tag_view_reads_its_verified_commit_tree() {
        let (_repo, ws) = fixture();
        crate::engine::rev_source::tests::git(
            ws.root(),
            &["-c", "tag.gpgSign=false", "tag", "-a", "v1", "-m", "test tag"],
        );
        let repo = crate::git::Repo::discover(ws.root()).unwrap();
        let tag = repo.resolve_rev("v1").unwrap();
        assert_ne!(tag, repo.resolve_rev("v1^{commit}").unwrap());
        ws.index_revision("v1").expect("index annotated tag");
        let view = view_name_for_rev(&tag[..7]);
        let root = ws.root().to_path_buf();
        drop(ws);
        let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
        let tagged = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
        let source = crate::engine::rev_source::RevSource::of(&tagged, "test")
            .expect("verify tagged view")
            .unwrap();
        assert_eq!(
            source.read(&crate::path::RelPath::from("lib.rs")).unwrap(),
            b"fn fixture() {}\n"
        );
    }

    #[test]
    fn direct_tree_and_tag_to_tree_views_read_their_stamped_tree() {
        let (_repo, ws) = fixture();
        let repo = crate::git::Repo::discover(ws.root()).unwrap();
        let tree = repo.resolve_rev("HEAD^{tree}").unwrap();
        crate::engine::rev_source::tests::git(
            ws.root(),
            &[
                "-c",
                "tag.gpgSign=false",
                "tag",
                "-a",
                "tree-tag",
                "-m",
                "test tree tag",
                &tree,
            ],
        );
        let tag = repo.resolve_rev("tree-tag").unwrap();
        let views = [tree, tag].map(|id| {
            assert!(repo.resolve_rev(&format!("{id}^{{commit}}")).is_err());
            ws.index_revision(&id).expect("index the tree-backed view");
            view_name_for_rev(&id[..7])
        });
        let root = ws.root().to_path_buf();
        drop(ws);
        let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
        for view in views {
            let workspace = Workspace::open(&engine, WorkspaceSpec::path(&root).view(&view)).unwrap();
            let source = crate::engine::rev_source::RevSource::of(&workspace, "test")
                .unwrap_or_else(|error| panic!("verify tree-backed view {view}: {error}"))
                .expect("a revision source");
            assert_eq!(
                source.read(&crate::path::RelPath::from("lib.rs")).unwrap(),
                b"fn fixture() {}\n"
            );
        }
    }
}
