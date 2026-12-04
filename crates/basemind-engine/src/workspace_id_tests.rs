use super::*;
use crate::data_root::DataRoot;
use crate::engine::EngineError;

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
fn a_default_identity_is_itself_a_valid_caller_supplied_one() {
    let id = WorkspaceId::from_root(Path::new("/no/such/repo"));
    assert_eq!(WorkspaceId::new(id.as_str()).unwrap(), id);
}

#[test]
fn a_safe_id_is_kept_as_given() {
    let longest = "a".repeat(MAX_ID_LEN);
    for id in ["a", "repo-1", "org.repo_main", "a9._-", longest.as_str(), "..x", "a.."] {
        assert_eq!(WorkspaceId::new(id).unwrap().as_str(), id);
        assert_eq!(GroupId::new(id).unwrap().to_string(), id);
    }
}

#[test]
fn an_unsafe_id_is_an_invalid_argument() {
    let too_long = "a".repeat(MAX_ID_LEN + 1);
    for id in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "a b",
        "caf\u{e9}",
        "Repo",
        "REPO-A",
        "a\0b",
        "../x",
        too_long.as_str(),
    ] {
        assert!(
            matches!(WorkspaceId::new(id), Err(EngineError::InvalidArgument(_))),
            "{id:?} as a workspace id"
        );
        assert!(
            matches!(GroupId::new(id), Err(EngineError::InvalidArgument(_))),
            "{id:?} as a group id"
        );
    }
}

#[test]
fn the_error_does_not_repeat_the_rejected_text() {
    let error = WorkspaceId::new("../../etc/passwd").unwrap_err().to_string();
    assert!(!error.contains("passwd"), "{error}");
}

#[test]
fn one_path_with_two_ids_has_two_cache_directories() {
    let data = DataRoot::new("/data");
    let (first, second) = (WorkspaceId::new("repo-a").unwrap(), WorkspaceId::new("repo-b").unwrap());
    assert_ne!(
        data.workspace_cache_dir_of(&first),
        data.workspace_cache_dir_of(&second)
    );
    assert_eq!(
        data.workspace_cache_dir_of(&first),
        Path::new("/data/cache/workspaces/repo-a")
    );
    assert_eq!(
        data.group_index_dir_of(&GroupId::new("team").unwrap()),
        Path::new("/data/cache/groups/team")
    );
}

#[test]
fn ids_differing_only_in_case_are_refused_so_they_cannot_share_a_directory() {
    assert!(WorkspaceId::new("repo-a").is_ok());
    for id in ["REPO-A", "Repo-a"] {
        assert!(
            matches!(WorkspaceId::new(id), Err(EngineError::InvalidArgument(_))),
            "{id}"
        );
        assert!(matches!(GroupId::new(id), Err(EngineError::InvalidArgument(_))), "{id}");
    }
}
