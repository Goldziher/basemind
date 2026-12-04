use super::*;
use crate::data_root::DataRoot;

#[test]
fn default_identities_are_the_keys_the_data_home_already_uses() {
    let root = Path::new("/no/such/repo");
    assert_eq!(WorkspaceId::from_root(root).as_str(), workspace_key(root));
    assert_eq!(GroupId::from_root(root).as_str(), repo_group_key(root));
    let data = DataRoot::new("/data");
    assert_eq!(
        data.workspace_cache_dir_of(&WorkspaceId::from_root(root)),
        data.workspace_cache_dir(root)
    );
    assert_eq!(
        data.group_index_dir_of(&GroupId::from_root(root)),
        data.group_index_dir(root)
    );
}

#[test]
fn an_identity_takes_each_supplied_part_and_derives_the_other() {
    let root = Path::new("/no/such/repo");
    let supplied = WorkspaceId::new("ws-a").unwrap();
    let identity = StoreIdentity::resolve(root, Some(supplied.clone()), None);
    assert_eq!(identity.workspace, supplied);
    assert_eq!(identity.group, GroupId::from_root(root));
    assert_eq!(
        StoreIdentity::from_root(root),
        StoreIdentity::resolve(root, None, None)
    );
}
