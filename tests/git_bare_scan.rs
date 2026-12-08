//! Issue #548: a scan whose root is a bare repository. The revision's files come from the object
//! database; the bare directory itself holds no work tree, so a work-tree pass finds no source in
//! it, and neither pass writes beside the repository.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use basemind::config::ConfigV1;
use basemind::git::Repo;
use basemind::scanner::{EmbedMode, ScanSource, scan};
use basemind::source_tree::GitTreeSource;
use basemind::store::{Store, VIEW_WORKING};

fn run(cwd: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// A normal clone with two commits and a bare clone of it. Returns `(normal, bare)`.
fn fixture(scratch: &Path) -> (PathBuf, PathBuf) {
    basemind::store::init_isolated_cache();
    let normal = dunce::canonicalize(scratch).expect("canonical scratch").join("normal");
    fs::create_dir_all(&normal).unwrap();
    run(&normal, &["init", "-q", "-b", "main"]);
    run(&normal, &["config", "commit.gpgsign", "false"]);
    fs::write(normal.join("a.rs"), "pub fn alpha() {}\n").unwrap();
    fs::write(normal.join("b.rs"), "pub fn beta() {}\n").unwrap();
    run(&normal, &["add", "."]);
    run(&normal, &["commit", "-qm", "first"]);
    fs::write(normal.join("a.rs"), "pub fn alpha() {}\npub fn gamma() {}\n").unwrap();
    run(&normal, &["commit", "-qam", "second"]);
    let bare = normal.parent().unwrap().join("mirror.git");
    run(
        scratch,
        &[
            "clone",
            "-q",
            "--bare",
            normal.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    (normal, bare)
}

fn listing(dir: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

fn scan_at(root: &Path, source: ScanSource) -> Store {
    let mut store = Store::open(root, VIEW_WORKING).expect("open the store");
    scan(
        root,
        &mut store,
        &ConfigV1::with_defaults(),
        source,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("scan");
    store
}

#[test]
fn a_bare_root_scanned_at_a_revision_indexes_that_revisions_files() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, bare) = fixture(tmp.path());
    let before = listing(&bare);

    let repo = Arc::new(Repo::open_bare(&bare).unwrap());
    let tree = GitTreeSource::new(repo, "HEAD").unwrap();
    let store = scan_at(&bare, ScanSource::Custom(Arc::new(tree)));

    assert_eq!(store.lookup("a.rs").expect("a.rs indexed").language, "rust");
    assert!(store.lookup("b.rs").is_some());
    let hits = basemind::query::search_symbols(&store, "gamma", None).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path.as_str(), Some("a.rs"));
    assert_eq!(
        listing(&bare),
        before,
        "the scan writes nothing into the bare repository"
    );
}

#[test]
fn a_bare_root_scanned_at_the_first_commit_does_not_see_the_second() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, bare) = fixture(tmp.path());
    let repo = Arc::new(Repo::open_bare(&bare).unwrap());
    let tree = GitTreeSource::new(repo, "HEAD~1").unwrap();
    let store = scan_at(&bare, ScanSource::Custom(Arc::new(tree)));
    assert_eq!(basemind::query::search_symbols(&store, "alpha", None).unwrap().len(), 1);
    assert!(
        basemind::query::search_symbols(&store, "gamma", None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_work_tree_pass_over_a_bare_root_indexes_no_source() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, bare) = fixture(tmp.path());
    let store = scan_at(&bare, ScanSource::WorkingTree);
    assert!(store.lookup("a.rs").is_none());
    assert!(store.lookup("b.rs").is_none());
}
