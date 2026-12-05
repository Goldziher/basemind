use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::config::Config;
use crate::scan_retrieval::Retrieval;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING};

const FILES: [(&str, &str); 3] = [
    ("src/a.rs", "pub fn alpha() -> u32 { 1 }\n"),
    ("src/b.rs", "pub fn beta() -> u32 { 2 }\n"),
    ("src/c.rs", "pub fn gamma() -> u32 { 3 }\n"),
];

fn config() -> Config {
    let mut config = crate::config::default_for_root(Path::new("."));
    config.code_search.enabled = false;
    config
}

fn marked_root() -> tempfile::TempDir {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("basemind.toml"), "[scan]\n").expect("marker");
    dir
}

fn scan_source(root: &Path, source: ScanSource<'_>, config: &Config) -> Store {
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    scan(root, &mut store, config, source, EmbedMode::Inline, Retrieval::none()).expect("scan");
    store
}

/// The file map of `store` for `FILES`: path, content hash, size and language.
fn file_map(store: &Store) -> Vec<(String, String, u64, String)> {
    FILES
        .iter()
        .map(|(rel, _)| {
            let entry = store.lookup(rel).unwrap_or_else(|| panic!("{rel} is indexed"));
            (
                (*rel).to_string(),
                entry.hash_hex.clone(),
                entry.size_bytes,
                entry.language.clone(),
            )
        })
        .collect()
}

fn checked_out() -> Vec<(String, String, u64, String)> {
    let dir = marked_root();
    for (rel, body) in FILES {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    file_map(&scan_source(dir.path(), ScanSource::WorkingTree, &config()))
}

fn git(root: &Path, args: &[&str]) {
    let output = crate::testing::git_command()
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

#[test]
fn a_memory_tree_lists_and_reads_its_files() {
    let tree = MemTreeSource::new(FILES);
    let mut listed = tree.list().expect("list");
    listed.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.path.to_str_lossy().into_owned())
            .collect::<Vec<_>>(),
        vec!["src/a.rs", "src/b.rs", "src/c.rs"]
    );
    assert_eq!(listed[0].size, FILES[0].1.len() as u64);
    assert_eq!(
        tree.read(&RelPath::from("src/a.rs"), u64::MAX).expect("read"),
        Some(FILES[0].1.as_bytes().to_vec())
    );
    assert_eq!(tree.read(&RelPath::from("missing.rs"), u64::MAX).expect("read"), None);
}

#[test]
fn a_memory_tree_refuses_a_file_over_the_allowed_size_without_copying_it() {
    let tree = MemTreeSource::new(FILES);
    let size = FILES[0].1.len() as u64;
    assert!(matches!(
        tree.read(&RelPath::from("src/a.rs"), size - 1),
        Err(SourceError::TooLarge { size: found }) if found == size
    ));
    assert_eq!(
        tree.read(&RelPath::from("src/a.rs"), size).expect("read"),
        Some(FILES[0].1.as_bytes().to_vec())
    );
}

#[test]
fn a_memory_tree_scan_matches_the_working_tree_scan_and_ignores_the_disk() {
    let expected = checked_out();
    let root = marked_root();
    // A file of the same name on disk with other bytes must not be what the scan reads.
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/a.rs"), "pub fn on_disk_only() {}\n").unwrap();
    let store = scan_source(
        root.path(),
        ScanSource::Custom(Arc::new(MemTreeSource::new(FILES))),
        &config(),
    );
    assert_eq!(file_map(&store), expected);
    assert!(
        store
            .lookup("src/a.rs")
            .is_some_and(|entry| entry.size_bytes == FILES[0].1.len() as u64)
    );
}

#[test]
fn a_bare_repository_commit_scans_like_the_checked_out_tree() {
    let expected = checked_out();
    let scratch = tempfile::tempdir().expect("tempdir");
    let normal = scratch.path().canonicalize().unwrap().join("normal");
    std::fs::create_dir_all(&normal).unwrap();
    git(&normal, &["init", "-q", "-b", "main"]);
    git(&normal, &["config", "commit.gpgsign", "false"]);
    for (rel, body) in FILES {
        let path = normal.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    git(&normal, &["add", "."]);
    git(&normal, &["commit", "-qm", "init"]);
    let bare = scratch.path().canonicalize().unwrap().join("mirror.git");
    git(
        scratch.path(),
        &[
            "clone",
            "-q",
            "--bare",
            normal.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );

    let repo = Arc::new(crate::git::Repo::open_bare(&bare).expect("bare"));
    let tree = GitTreeSource::new(repo, "HEAD").expect("tree");
    assert_eq!(tree.sha().len(), 40);
    let size = FILES[0].1.len() as u64;
    assert!(matches!(
        tree.read(&RelPath::from("src/a.rs"), size - 1),
        Err(SourceError::TooLarge { size: found }) if found == size
    ));
    assert_eq!(
        tree.read(&RelPath::from("src/a.rs"), size).expect("read"),
        Some(FILES[0].1.as_bytes().to_vec())
    );
    assert_eq!(tree.read(&RelPath::from("missing.rs"), 0).expect("read"), None);
    let root = marked_root();
    let store = scan_source(root.path(), ScanSource::Custom(Arc::new(tree)), &config());
    assert_eq!(file_map(&store), expected);
}

#[test]
fn a_file_over_the_size_cap_is_skipped_not_indexed() {
    let root = marked_root();
    let mut config = config();
    config.scan.max_file_bytes = 16;
    let tree = MemTreeSource::new([("small.rs", "fn a() {}\n"), ("big.rs", "fn big_function_name() {}\n")]);
    let store = scan_source(root.path(), ScanSource::Custom(Arc::new(tree)), &config);
    assert!(store.lookup("small.rs").is_some());
    assert!(store.lookup("big.rs").is_none());
}
