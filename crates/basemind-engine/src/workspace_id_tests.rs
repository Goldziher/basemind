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
