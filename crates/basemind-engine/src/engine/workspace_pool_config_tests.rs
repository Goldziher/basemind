//! The pool's bounds come from the [`PoolConfig`] it is built with. Included from `workspace_pool.rs`,
//! whose fixtures `super` resolves to.

use std::time::Duration;

use crate::pool_config::{DEFAULT_READ_STACK_IDLE_TTL, PoolConfig};

use super::tests::{canonical, workspace_with_sources};
use super::*;

/// Five workspaces through a pool of two hot entries: the least recently used are evicted one by one,
/// and an evicted workspace's writer lock is released so another process may open it.
#[test]
fn five_workspaces_through_a_hot_cap_of_two_evict_the_least_recently_used_and_free_their_locks() {
    store::init_isolated_cache();
    let pool = WorkspacePool::with_config(PoolConfig::default().with_hot_cap(2));
    let roots: Vec<tempfile::TempDir> = (0..5).map(|_| workspace_with_sources()).collect();

    for root in &roots {
        pool.rescan(root.path(), None, false, false, &ScanCancel::default())
            .expect("scan workspace");
        assert!(pool.len() <= 2, "the pool never holds more than its hot cap");
    }

    let hot: Vec<PathBuf> = pool.accessed().into_iter().map(|workspace| workspace.root).collect();
    assert_eq!(hot.len(), 2);
    assert!(hot.contains(&canonical(&roots[3])), "the second most recent stays hot");
    assert!(hot.contains(&canonical(&roots[4])), "the most recent stays hot");

    for evicted in &roots[..3] {
        let dir = store::workspace_cache_dir(&canonical(evicted));
        assert!(
            matches!(store::probe_writer_lock(&dir), store::WriterProbe::Free),
            "an evicted workspace's writer lock is released"
        );
        // The lock is gone, not merely reported free: a fresh writer can take it.
        let reopened = Store::open(&canonical(evicted), VIEW_WORKING);
        assert!(
            reopened.is_ok(),
            "an evicted workspace's store can be opened by the next writer: {:?}",
            reopened.err()
        );
    }
    for hot_root in &roots[3..] {
        let dir = store::workspace_cache_dir(&canonical(hot_root));
        assert!(
            matches!(store::probe_writer_lock(&dir), store::WriterProbe::Held { .. }),
            "a hot workspace keeps its writer lock"
        );
    }
}

#[test]
fn the_pool_takes_its_bounds_from_the_config_it_is_built_with() {
    let config = PoolConfig::default()
        .with_hot_cap(7)
        .with_warm_read_stack_cap(5)
        .with_read_stack_idle_ttl(Duration::from_secs(30));

    let pool = WorkspacePool::with_config(config);

    assert_eq!(pool.config, config);
}

#[test]
fn a_pool_built_from_a_hot_cap_alone_keeps_the_default_idle_clock() {
    let pool = WorkspacePool::new(3);

    assert_eq!(pool.config.hot_cap, 3);
    assert_eq!(pool.config.read_stack_idle_ttl, DEFAULT_READ_STACK_IDLE_TTL);
}
