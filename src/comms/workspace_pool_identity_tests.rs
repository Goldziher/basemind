//! Identity-keying tests for [`WorkspacePool`](super::WorkspacePool): a request that names a
//! workspace id the pool already holds under another identity must be refused, never served the
//! hot entry. Split from `workspace_pool_tests.rs` to keep each under the module-size cap.

use super::*;

/// A different group id under a hot workspace id is REFUSED, not served the hot entry: the entry is
/// keyed by the workspace id, and answering it would read another group's index and memory. Before
/// the identity check, the second request got the first entry's stack silently.
#[test]
fn a_different_group_id_under_a_hot_workspace_id_is_refused() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    let first = crate::workspace_target::WorkspaceTarget::with_ids(ws.path(), Some("shared-ws"), Some("group-one"))
        .expect("first target");
    pool.rescan(&first, None, false, false, &ScanCancel::default())
        .expect("scan the first group");

    let second = crate::workspace_target::WorkspaceTarget::with_ids(ws.path(), Some("shared-ws"), Some("group-two"))
        .expect("second target");
    match pool.rescan(&second, None, false, false, &ScanCancel::default()) {
        Err(WorkspacePoolError::IdentityConflict {
            workspace,
            open_group,
            requested_group,
        }) => {
            assert_eq!(workspace, "shared-ws");
            assert_eq!(open_group, "group-one");
            assert_eq!(requested_group, "group-two");
        }
        other => panic!("expected IdentityConflict, got {other:?}"),
    }
    assert_eq!(
        pool.with_workspace(&first, |store| store.identity.group.as_str().to_owned())
            .expect("the hot entry is unchanged"),
        "group-one"
    );
}

/// A request naming only a group id maps to the root-derived workspace key, so it hits the hot
/// default workspace — and must be refused rather than served the default group.
#[test]
fn a_group_id_alone_does_not_hit_the_root_derived_workspace() {
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let ws = workspace_with_sources();
    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("scan the default workspace");

    let grouped = crate::workspace_target::WorkspaceTarget::with_ids(ws.path(), None, Some("group-two"))
        .expect("group-only target");
    assert_eq!(
        grouped.key(),
        store::workspace_key(ws.path()),
        "no workspace id keeps the root-derived pool key"
    );
    match pool.rescan(&grouped, None, false, false, &ScanCancel::default()) {
        Err(WorkspacePoolError::IdentityConflict {
            open_group,
            requested_group,
            ..
        }) => {
            assert_eq!(open_group, store::repo_group_key(ws.path()));
            assert_eq!(requested_group, "group-two");
        }
        other => panic!("expected IdentityConflict, got {other:?}"),
    }
}
