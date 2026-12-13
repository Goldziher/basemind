use super::*;

#[test]
fn the_repository_root_and_a_subdirectory_give_prefixes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(repo.join("svc/api")).expect("mkdir");
    assert_eq!(
        project_prefix(&repo, &format!("file://{}", repo.display())),
        Ok(String::new())
    );
    assert_eq!(
        project_prefix(&repo, &format!("file://{}/svc/api", repo.display())),
        Ok("svc/api/".to_string())
    );
    assert_eq!(project_prefix(&repo, ""), Ok(String::new()));
}

#[test]
fn a_project_root_outside_the_repository_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let other = tempfile::tempdir().expect("tempdir");
    let error = project_prefix(dir.path(), &format!("file://{}", other.path().display())).expect_err("outside");
    assert!(matches!(error, RootError::Outside { .. }), "{error}");
}

#[test]
fn a_sibling_directory_with_a_shared_name_prefix_is_outside() {
    let parent = tempfile::tempdir().expect("tempdir");
    let repo = parent.path().join("repo");
    let sibling = parent.path().join("repo-evil");
    std::fs::create_dir_all(&repo).expect("mkdir");
    std::fs::create_dir_all(&sibling).expect("mkdir");
    let error = project_prefix(&repo, &format!("file://{}", sibling.display())).expect_err("outside");
    assert!(matches!(error, RootError::Outside { .. }), "{error}");
}

#[test]
fn a_root_that_is_not_a_file_uri_is_refused() {
    assert_eq!(
        project_prefix(Path::new("/repo"), "https://example.com/x"),
        Err(RootError::NotFileUri("https://example.com/x".to_string()))
    );
}

#[test]
fn percent_escapes_in_the_uri_are_decoded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(repo.join("my dir")).expect("mkdir");
    assert_eq!(
        project_prefix(&repo, &format!("file://{}/my%20dir", repo.display())),
        Ok("my dir/".to_string())
    );
}

#[test]
fn document_paths_join_the_prefix_and_normalise() {
    assert_eq!(repo_relative("", "a/b.go"), Some("a/b.go".to_string()));
    assert_eq!(repo_relative("svc/", "./a//b.go"), Some("svc/a/b.go".to_string()));
}

#[test]
fn document_paths_that_leave_the_repository_are_refused() {
    for bad in [
        "",
        "/etc/passwd",
        "../x.go",
        "a/../../x.go",
        "a\\b.go",
        "a\0b",
        ".",
        "./",
    ] {
        assert_eq!(repo_relative("svc/", bad), None, "{bad:?}");
    }
}
