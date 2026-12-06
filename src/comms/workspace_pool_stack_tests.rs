//! Hosted read stacks against the eviction sweeps: when a session's pin is taken, and what a drain
//! releases.

use std::sync::Arc;
use std::time::Duration;

use super::{DEFAULT_HOT_CAP, WorkspacePool, hosted_stack, no_history, settled, workspace_with_sources};

/// A sweep that runs the moment a stack is handed out must find it pinned. When the pin was a
/// second step, a trim or idle sweep in between dropped the stack under the session, which then
/// served an orphan whose watcher had stopped while the next session built a second stack.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stack_is_pinned_before_it_is_handed_out() {
    crate::store::init_isolated_cache();
    let pool = Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();

    let (shared, conn) = pool
        .serve_conn(workspace.path(), no_history())
        .await
        .expect("build hosted read stack");
    assert_eq!(
        pool.evict_idle_read_stacks(Duration::ZERO),
        0,
        "a stack with a session is not idle"
    );
    assert_eq!(pool.warm_read_stacks(), 1);

    drop(conn);
    drop(shared);
    assert_eq!(
        pool.evict_idle_read_stacks(Duration::ZERO),
        1,
        "unpinned once the session ends"
    );
}

/// A drain sheds every hosted stack, pinned or not. A stack holds the pool (its writer) and the
/// broker's git-history index, so a stack left in its slot kept both alive, with the comms
/// store and every workspace store, after the daemon lock had been released.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shedding_releases_every_stack_and_its_watcher() {
    crate::store::init_isolated_cache();
    let pool = Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    // Indexed first, so the stack boots into the catch-up pass, which lets go of it before the
    // workspace reads settled; an initial scan leaves an embedding pass holding it. ~keep
    pool.rescan(
        workspace.path(),
        None,
        false,
        false,
        &crate::scanner::ScanCancel::default(),
    )
    .expect("scan workspace");
    let (shared, conn) = pool
        .serve_conn(workspace.path(), no_history())
        .await
        .expect("build hosted read stack");
    settled(&shared).await;
    let weak = Arc::downgrade(&shared.workspace);
    let watcher_exited = only_watcher_exited(&pool);
    drop(shared);

    assert_eq!(pool.shed_read_stacks().await, 1);
    assert_eq!(pool.warm_read_stacks(), 0);
    watcher_exited.await;
    assert_eq!(weak.strong_count(), 0, "the stack and its watcher are released");
    drop(conn);
}

/// A watcher that exits drops its watch counts: `index_status` stops reporting watches nobody holds
/// and directories nobody is failing to watch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exited_watcher_leaves_no_watches_in_index_status() {
    crate::store::init_isolated_cache();
    let pool = Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    pool.rescan(
        workspace.path(),
        None,
        false,
        false,
        &crate::scanner::ScanCancel::default(),
    )
    .expect("scan workspace");
    let shared = hosted_stack(&pool, workspace.path()).await;
    let served = Arc::clone(&shared.workspace);
    served.watch_health.record(5, 2);
    let watcher_exited = only_watcher_exited(&pool);
    drop(shared);

    assert_eq!(pool.shed_read_stacks().await, 1);
    watcher_exited.await;
    assert_eq!((served.watch_health.held(), served.watch_health.unwatched()), (0, 0));
    let status = served
        .index_status(crate::engine::types::index::IndexStatusParams {})
        .expect("index_status");
    assert_eq!(status.watches, None);
}

/// The group database behind `root`'s writer handle, held weakly: the allocation outlives the
/// database, so a later handle can be told apart from it by address.
fn writer_group(pool: &WorkspacePool, root: &std::path::Path) -> std::sync::Weak<crate::index::group::GroupDb> {
    pool.with_workspace(root, |store| {
        let db = store.index_db.as_ref().expect("the writer holds the index");
        Arc::downgrade(&db.group.as_ref().expect("a group view").group)
    })
    .expect("hot workspace")
}

/// A poisoned writer handle is replaced by a NEW database even while a hosted stack serves the
/// workspace. The hosted store used to own a clone of the handle, so the reopen found the poisoned
/// database still open, got it back from the process registry, and every later commit failed.
///
/// The stack settles before the poisoning: its boot catch-up is a whole-tree pass through the same
/// writer, so a catch-up still pending would meet the poison first and reopen the database before
/// the test's own pass ran (issue #202). Its watcher scans only on a file event, and nothing in the
/// tree changes until the database has been replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_poisoned_index_is_reopened_while_a_hosted_stack_serves_the_workspace() {
    crate::store::init_isolated_cache();
    let pool = Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    let root = workspace.path();
    pool.rescan(root, None, true, false, &crate::scanner::ScanCancel::default())
        .expect("scan");
    let (shared, conn) = pool.serve_conn(root, no_history()).await.expect("hosted stack");
    settled(&shared).await;
    assert!(
        shared.workspace.store_read().read_index_view().is_some(),
        "the hosted store reads the writer's index"
    );

    let poisoned = writer_group(&pool, root);
    pool.with_workspace(root, |store| {
        let db = store.index_db.as_ref().expect("index");
        db.record_commit_error(&crate::index::IndexError::Fjall(fjall::Error::Poisoned));
        assert!(db.is_poisoned());
    })
    .expect("hot workspace");

    let rescan = {
        let (pool, root) = (Arc::clone(&pool), root.to_path_buf());
        tokio::task::spawn_blocking(move || pool.rescan(&root, None, true, false, &Default::default()))
            .await
            .expect("join")
    };
    assert!(
        matches!(
            &rescan,
            Err(super::super::WorkspacePoolError::Scan(crate::scanner::ScanError::IndexFault(reason)))
                if reason.starts_with("index handle poisoned")
        ),
        "the test's own pass meets the poisoned handle: {rescan:?}"
    );

    let reopened = writer_group(&pool, root);
    assert!(
        poisoned.upgrade().is_none(),
        "every handle on the poisoned database was released"
    );
    assert!(!std::sync::Weak::ptr_eq(&poisoned, &reopened), "a different database");
    std::fs::write(root.join("gamma.rs"), "pub fn gamma() -> u32 { 3 }\n").expect("write gamma");
    // ~keep The watcher may commit gamma.rs before this pass takes the writer, so the pass's counts
    // ~keep say nothing; the row the hosted store reads afterwards is the proof either way.
    let (_, cancelled) = {
        let (pool, root) = (Arc::clone(&pool), root.to_path_buf());
        tokio::task::spawn_blocking(move || pool.rescan(&root, None, true, false, &Default::default()))
            .await
            .expect("join")
            .expect("the reopened handle commits")
    };
    assert!(!cancelled);
    let hosted = shared.workspace.store_read().read_index_view();
    let hosted = hosted.expect("the hosted store reads the reopened index");
    assert_eq!(
        hosted.symbols_by_name_lookup("gamma", 8).len(),
        1,
        "the hosted store reads gamma.rs from the new database"
    );
    drop((shared, conn));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_eviction_stops_hosted_watcher_and_releases_read_stack() {
    crate::store::init_isolated_cache();
    let pool = Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    pool.rescan(
        workspace.path(),
        None,
        false,
        false,
        &crate::scanner::ScanCancel::default(),
    )
    .expect("scan workspace");

    // ~keep Settled: the catch-up pass holds the stack until it ends, as any scan of it would.
    let shared = hosted_stack(&pool, workspace.path()).await;
    let weak = Arc::downgrade(&shared.workspace);
    let watcher_exited = only_watcher_exited(&pool);
    drop(shared);

    assert_eq!(
        pool.evict_idle(Duration::ZERO),
        1,
        "workspace is removed from the hot pool"
    );
    watcher_exited.await;
    assert_eq!(
        weak.strong_count(),
        0,
        "once its watcher has exited, nothing holds the evicted read stack"
    );
}

/// Resolves once the watcher of `pool`'s only hosted stack has exited, after the stack is dropped.
/// A stopping watcher hands its OS stream back and releases the stack on its own thread, so how
/// long that takes is up to the scheduler; the bound here is a hang guard, not a deadline.
fn only_watcher_exited(pool: &WorkspacePool) -> impl std::future::Future<Output = ()> + use<> {
    let entries = pool.entries();
    assert_eq!(entries.len(), 1, "one hosted workspace");
    let stacks = pool.stacks();
    let stack_slot = stacks.get(entries[0].key()).expect("a stack slot");
    let held = stack_slot.slot.try_lock().expect("the stack slot is free");
    let exited = held.as_ref().expect("a hosted stack").watcher_exited();
    drop(held);
    async move {
        tokio::time::timeout(Duration::from_secs(120), exited.wait())
            .await
            .expect("the watcher thread exits");
    }
}

/// The idle sweep runs on the pool's own read-stack clock: a pool configured with a zero window
/// sheds an unused stack at once, and one configured with a long window keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_idle_sweep_uses_the_read_stack_ttl_the_pool_was_configured_with() {
    use crate::pool_config::PoolConfig;

    crate::store::init_isolated_cache();
    for (ttl, dropped) in [(Duration::from_secs(3600), 0), (Duration::ZERO, 1)] {
        // A pool that keeps its stack holds the workspace's store lock, so each pool gets its own tree.
        let workspace = workspace_with_sources();
        let pool = Arc::new(WorkspacePool::with_config(
            PoolConfig::default().with_read_stack_idle_ttl(ttl),
        ));
        drop(hosted_stack(&pool, workspace.path()).await);
        assert_eq!(pool.evict_read_stacks_past_idle_ttl(), dropped, "ttl {ttl:?}");
    }
}

/// Shedding a warm read stack over the cap hands its freed pages back to the OS: the stack is the
/// O(corpus) half of a hot workspace, and an idle daemon must not keep it resident.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shedding_a_read_stack_over_the_cap_releases_memory() {
    crate::store::init_isolated_cache();
    let workspaces = crate::config::engine::current().pool.warm_read_stack_cap + 1;
    let pool = Arc::new(WorkspacePool::new(workspaces.max(DEFAULT_HOT_CAP)));
    let roots: Vec<tempfile::TempDir> = (0..workspaces).map(|_| workspace_with_sources()).collect();

    for root in &roots[..workspaces - 1] {
        drop(hosted_stack(&pool, root.path()).await);
    }
    let before = crate::allocator::releases();
    drop(hosted_stack(&pool, roots[workspaces - 1].path()).await);

    assert!(
        crate::allocator::releases() > before,
        "the over-cap shed released memory"
    );
    assert_eq!(pool.warm_read_stacks(), workspaces - 1, "the cap holds");
}
