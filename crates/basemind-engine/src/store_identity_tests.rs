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
    let (first_repo, second_repo) = (tempfile::tempdir().expect("tempdir"), tempfile::tempdir().expect("tempdir"));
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
}
