use super::*;
use crate::workspace_id::{GroupId, WorkspaceId};

fn identity(workspace: &str, group: &str) -> StoreIdentity {
    StoreIdentity {
        workspace: WorkspaceId::new(workspace).expect("workspace id"),
        group: GroupId::new(group).expect("group id"),
    }
}

#[test]
fn a_store_opened_without_an_identity_names_its_directories_by_the_root() {
    init_isolated_cache();
    let repo = tempfile::tempdir().expect("tempdir");
    let store = Store::open(repo.path(), VIEW_WORKING).expect("open");
    assert_eq!(store.identity, StoreIdentity::from_root(repo.path()));
    assert_eq!(store.basemind_dir, workspace_cache_dir(repo.path()));
}

#[test]
fn two_ids_at_one_path_use_disjoint_cache_directories() {
    init_isolated_cache();
    let repo = tempfile::tempdir().expect("tempdir");
    let first = Store::open_with_identity(
        repo.path(),
        VIEW_WORKING,
        LockHolder::Maintenance,
        identity("id-one", "group-one"),
    )
    .expect("first");
    let second = Store::open_with_identity(
        repo.path(),
        VIEW_WORKING,
        LockHolder::Maintenance,
        identity("id-two", "group-two"),
    )
    .expect("a second id at the same path is not blocked by the first's lock");

    assert_ne!(first.basemind_dir, second.basemind_dir);
    assert_eq!(first.basemind_dir.file_name().and_then(|n| n.to_str()), Some("id-one"));
    let data = &first.data_root;
    assert_ne!(
        data.group_index_dir_of(&first.identity.group),
        data.group_index_dir_of(&second.identity.group)
    );
}

#[test]
fn one_id_at_two_paths_reuses_one_cache_directory_and_records_the_last_root() {
    init_isolated_cache();
    let (first_repo, second_repo) = (
        tempfile::tempdir().expect("tempdir"),
        tempfile::tempdir().expect("tempdir"),
    );
    let ids = || identity("shared-id", "shared-group");

    let dir = {
        let store =
            Store::open_with_identity(first_repo.path(), VIEW_WORKING, LockHolder::Maintenance, ids()).expect("first");
        store.basemind_dir.clone()
    };
    let store =
        Store::open_with_identity(second_repo.path(), VIEW_WORKING, LockHolder::Maintenance, ids()).expect("second");

    assert_eq!(store.basemind_dir, dir);
    let marker = read_workspace_marker(&dir).expect("marker");
    assert_eq!(marker.root, second_repo.path().canonicalize().expect("canonical"));
    assert_eq!(marker.group.as_deref(), Some("shared-group"));
}

#[test]
fn a_supplied_group_keys_the_marker_and_the_memory_directory() {
    init_isolated_cache();
    let repo = tempfile::tempdir().expect("tempdir");
    let store = Store::open_with_identity(
        repo.path(),
        VIEW_WORKING,
        LockHolder::Maintenance,
        identity("ws", "grp"),
    )
    .expect("open");
    let marker = read_workspace_marker(&store.basemind_dir).expect("marker");
    assert_eq!(marker.group.as_deref(), Some("grp"));
    assert_eq!(
        store.data_root.memory_store_dir_of(&store.identity.group),
        store.data_root.group_memory_store_dir("grp")
    );
    assert_eq!(
        recorded_index_format(&store.data_root.group_index_dir_of(&store.identity.group)),
        Some(crate::version::INDEX_FORMAT),
        "a writer open records the index format in the group marker"
    );
}

mod lock {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::store_lock_backend::{SharedLock, WorkspaceLock, WorkspaceLockGuard};

    struct Recording {
        acquired: Arc<AtomicUsize>,
        released: Arc<AtomicUsize>,
        refuse: bool,
    }

    struct Held(Arc<AtomicUsize>);

    impl WorkspaceLockGuard for Held {}

    impl Drop for Held {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl WorkspaceLock for Recording {
        fn acquire(
            &self,
            basemind_dir: &Path,
            _holder: LockHolder,
            _wait: Option<Duration>,
        ) -> Result<Box<dyn WorkspaceLockGuard>, StoreError> {
            self.acquired.fetch_add(1, Ordering::SeqCst);
            if self.refuse {
                return Err(StoreError::Locked {
                    path: basemind_dir.join(LOCK_FILE),
                    holder: None,
                });
            }
            Ok(Box::new(Held(Arc::clone(&self.released))))
        }
    }

    fn recording(refuse: bool) -> (SharedLock, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (acquired, released) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let lock = SharedLock::new(Recording {
            acquired: Arc::clone(&acquired),
            released: Arc::clone(&released),
            refuse,
        });
        (lock, acquired, released)
    }

    #[test]
    fn a_supplied_lock_is_acquired_once_per_open_and_released_on_drop() {
        init_isolated_cache();
        let repo = tempfile::tempdir().expect("tempdir");
        let (lock, acquired, released) = recording(false);
        let store = Store::open_with_lock(
            repo.path(),
            VIEW_WORKING,
            LockHolder::custom("a host process"),
            StoreIdentity::from_root(repo.path()),
            lock,
        )
        .expect("open");
        assert_eq!(
            (acquired.load(Ordering::SeqCst), released.load(Ordering::SeqCst)),
            (1, 0)
        );
        drop(store);
        assert_eq!(
            (acquired.load(Ordering::SeqCst), released.load(Ordering::SeqCst)),
            (1, 1)
        );
    }

    #[test]
    fn a_refusing_lock_fails_the_open_with_the_store_busy_error() {
        init_isolated_cache();
        let repo = tempfile::tempdir().expect("tempdir");
        let (lock, acquired, _released) = recording(true);
        let error = Store::open_with_lock(
            repo.path(),
            VIEW_WORKING,
            LockHolder::Serve,
            StoreIdentity::from_root(repo.path()),
            lock,
        )
        .err()
        .expect("a refused lock fails the open");
        assert!(error.is_lock_contention(), "{error}");
        assert_eq!(acquired.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_custom_holder_names_itself_in_the_contention_message() {
        assert_eq!(LockHolder::custom("the host").command(), "the host");
        assert_eq!(LockHolder::Serve.command(), "basemind serve");
        assert_ne!(LockHolder::Serve, LockHolder::custom("basemind serve!"));
    }
}
