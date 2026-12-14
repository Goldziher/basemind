use super::*;

fn touch(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, bytes).expect("write");
}

#[test]
fn discovery_finds_scip_files_at_the_root_and_in_the_known_directories() {
    let dir = tempfile::tempdir().expect("tempdir");
    touch(dir.path(), "index.scip", b"a");
    touch(dir.path(), ".scip/go.scip", b"bb");
    touch(dir.path(), "build/x.scip", b"c");
    touch(dir.path(), "target/y.scip", b"d");
    touch(dir.path(), "src/deep.scip", b"e");
    touch(dir.path(), "notes.txt", b"f");
    let rels: Vec<String> = discover(dir.path()).into_iter().map(|a| a.rel).collect();
    assert_eq!(
        rels,
        vec![".scip/go.scip", "build/x.scip", "index.scip", "target/y.scip"]
    );
}

#[test]
fn discovery_reports_a_hiedb_and_a_swiftpm_index_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    touch(dir.path(), "project.hiedb", b"db");
    std::fs::create_dir_all(dir.path().join(".build/arm64-apple-macosx/index/store")).expect("mkdir");
    let found = discover(dir.path());
    let formats: Vec<(String, ExternalIndexFormat)> = found.into_iter().map(|a| (a.rel, a.format)).collect();
    assert_eq!(
        formats,
        vec![
            (
                ".build/arm64-apple-macosx/index/store".to_string(),
                ExternalIndexFormat::Indexstore
            ),
            ("project.hiedb".to_string(), ExternalIndexFormat::Hiedb),
        ]
    );
}

#[test]
fn discovery_of_an_empty_tree_is_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(discover(dir.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn discovery_never_follows_a_symlinked_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("tempdir");
    touch(outside.path(), "secret.scip", b"s");
    std::os::unix::fs::symlink(outside.path().join("secret.scip"), dir.path().join("index.scip")).expect("symlink");
    assert!(discover(dir.path()).is_empty());
    assert!(match_entry_path(dir.path(), "index.scip").is_none());
}

#[test]
fn a_literal_path_resolves_to_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    touch(dir.path(), "out/index.scip", b"abc");
    let found = match_entry_path(dir.path(), "out/index.scip").expect("found");
    assert_eq!(found.size_bytes, 3);
    assert!(match_entry_path(dir.path(), "out/other.scip").is_none());
}

#[test]
fn a_glob_matches_files_below_its_literal_base_and_not_across_separators_for_star() {
    let dir = tempfile::tempdir().expect("tempdir");
    touch(dir.path(), "out/a.scip", b"a");
    touch(dir.path(), "out/sub/b.scip", b"bb");
    assert_eq!(match_entry_path(dir.path(), "out/*.scip").expect("found").size_bytes, 1);
    assert!(match_entry_path(dir.path(), "out/**/*.scip").is_some());
    assert!(match_entry_path(dir.path(), "out/*.nope").is_none());
}

#[test]
fn a_glob_with_no_literal_base_walks_from_the_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    touch(dir.path(), "x.scip", b"a");
    assert!(match_entry_path(dir.path(), "*.scip").is_some());
}

#[test]
fn an_index_store_directory_resolves_literally_and_by_glob() {
    let dir = tempfile::tempdir().expect("tempdir");
    touch(dir.path(), ".build/arm64-apple-macosx/index/store/v5/units/a", b"x");
    let literal = match_store_dir(dir.path(), ".build/arm64-apple-macosx/index/store").expect("literal");
    assert_eq!(literal.path, dir.path().join(".build/arm64-apple-macosx/index/store"));
    assert_eq!(literal.size_bytes, 0);
    let globbed = match_store_dir(dir.path(), ".build/*/index/store").expect("glob");
    assert_eq!(globbed.path, literal.path);
}

#[test]
fn a_file_or_a_missing_path_is_not_an_index_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    touch(dir.path(), "store", b"x");
    assert!(match_store_dir(dir.path(), "store").is_none());
    assert!(match_store_dir(dir.path(), "nothing").is_none());
    assert!(match_store_dir(dir.path(), ".build/*/index/store").is_none());
}
