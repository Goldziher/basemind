use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::config::Config;
use crate::scan_retrieval::Retrieval;
use crate::scanner::{EmbedMode, ScanReport, ScanSource, scan};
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

fn age(path: &Path) {
    let when = SystemTime::now() - Duration::from_secs(3600);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(when)
        .expect("set mtime");
}

/// A committed checkout whose files are an hour old, so the staging index holds no racily clean entry.
fn checkout() -> tempfile::TempDir {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    std::fs::write(root.join("basemind.toml"), "[scan]\n").expect("marker");
    for (rel, body) in FILES {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, body).expect("write");
        age(&path);
    }
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "base"]);
    dir
}

fn rescan(root: &Path, store: &mut Store) -> ScanReport {
    scan(
        root,
        store,
        &config(),
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        Retrieval::none(),
    )
    .expect("scan")
}

/// Give every indexed file a stamp the files on disk do not have, as a fresh clone does.
fn restamp_as_if_cloned(store: &mut Store) {
    for (rel, _) in FILES {
        let entry = store.lookup(rel).expect("indexed").clone();
        store.upsert(
            rel,
            crate::store::FileEntry {
                mtime: entry.mtime + 7_000_000_000,
                ..entry
            },
        );
    }
}

#[test]
fn a_scan_records_the_blob_id_the_checkout_index_holds() {
    let dir = checkout();
    let root = dir.path().canonicalize().expect("canonical");
    let mut store = Store::open(&root, VIEW_WORKING).expect("open");
    rescan(&root, &mut store);
    let expected = crate::git::Repo::discover(&root)
        .expect("repo")
        .resolve_rev("HEAD:src/a.rs")
        .expect("blob");
    assert_eq!(
        store.lookup("src/a.rs").expect("indexed").git_oid.as_deref(),
        Some(expected.as_str())
    );
}

#[test]
fn a_restamped_checkout_reads_no_file_and_the_entries_take_the_new_stamp() {
    let dir = checkout();
    let root = dir.path().canonicalize().expect("canonical");
    let mut store = Store::open(&root, VIEW_WORKING).expect("open");
    rescan(&root, &mut store);
    let stamps: Vec<i64> = FILES
        .iter()
        .map(|(rel, _)| store.lookup(rel).expect("indexed").mtime)
        .collect();
    restamp_as_if_cloned(&mut store);

    let report = rescan(&root, &mut store);

    assert_eq!(report.stats.updated, 0, "no file is read again");
    for ((rel, _), stamp) in FILES.iter().zip(stamps) {
        assert_eq!(
            store.lookup(rel).expect("indexed").mtime,
            stamp,
            "{rel} takes the stamp on disk"
        );
    }
}

#[test]
fn an_edited_file_is_read_again_and_its_neighbours_are_not() {
    let dir = checkout();
    let root = dir.path().canonicalize().expect("canonical");
    let mut store = Store::open(&root, VIEW_WORKING).expect("open");
    rescan(&root, &mut store);
    restamp_as_if_cloned(&mut store);
    // The same size, other bytes, and a new stamp: the checkout's index no longer vouches for it.
    std::fs::write(root.join("src/a.rs"), "pub fn alpha() -> u32 { 9 }\n").expect("edit");

    let report = rescan(&root, &mut store);

    assert_eq!(report.stats.updated, 1);
    assert_eq!(store.lookup("src/a.rs").expect("indexed").git_oid, None);
}

#[test]
fn an_untracked_file_has_no_blob_id() {
    let dir = checkout();
    let root = dir.path().canonicalize().expect("canonical");
    std::fs::write(root.join("src/new.rs"), "pub fn fresh() {}\n").expect("write");
    age(&root.join("src/new.rs"));
    let mut store = Store::open(&root, VIEW_WORKING).expect("open");
    rescan(&root, &mut store);
    assert_eq!(store.lookup("src/new.rs").expect("indexed").git_oid, None);
}

#[test]
fn a_directory_that_is_not_a_checkout_root_has_no_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(super::CheckoutIndex::load(dir.path()).is_none());
}
