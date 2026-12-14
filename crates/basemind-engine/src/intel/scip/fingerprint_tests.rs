use std::time::{Duration, SystemTime};

use super::*;

fn write(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).expect("write");
}

#[test]
fn an_untouched_file_has_a_stable_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("index.scip");
    write(&path, b"abc");
    let first = IndexFingerprint::of(&path, 14).expect("fingerprint");
    let second = IndexFingerprint::of(&path, 14).expect("fingerprint");
    assert_eq!(first.key(), second.key());
}

#[test]
fn the_resolver_epoch_is_part_of_the_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("index.scip");
    write(&path, b"abc");
    let old = IndexFingerprint::of(&path, 13).expect("fingerprint");
    let new = IndexFingerprint::of(&path, 14).expect("fingerprint");
    assert_ne!(old.key(), new.key());
}

#[test]
fn a_size_or_content_change_at_either_end_changes_the_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("index.scip");
    let big = vec![7u8; 3 * 1024 * 1024];
    write(&path, &big);
    let before = IndexFingerprint::of(&path, 1).expect("fingerprint");

    let mut head_changed = big.clone();
    head_changed[0] = 8;
    write(&path, &head_changed);
    assert_ne!(
        IndexFingerprint::of(&path, 1).expect("fingerprint").edge_digest,
        before.edge_digest
    );

    let mut tail_changed = big.clone();
    *tail_changed.last_mut().expect("byte") = 9;
    write(&path, &tail_changed);
    assert_ne!(
        IndexFingerprint::of(&path, 1).expect("fingerprint").edge_digest,
        before.edge_digest
    );

    write(&path, &big[..big.len() - 1]);
    assert_ne!(IndexFingerprint::of(&path, 1).expect("fingerprint").size, before.size);
}

#[test]
fn a_change_in_the_unhashed_middle_is_caught_by_size_or_mtime_not_the_digest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("index.scip");
    let mut bytes = vec![7u8; 3 * 1024 * 1024];
    write(&path, &bytes);
    let before = IndexFingerprint::of(&path, 1).expect("fingerprint");
    bytes[1_500_000] = 1;
    write(&path, &bytes);
    let file = File::options().write(true).open(&path).expect("open");
    file.set_modified(SystemTime::now() + Duration::from_secs(5))
        .expect("mtime");
    let after = IndexFingerprint::of(&path, 1).expect("fingerprint");
    assert_eq!(after.edge_digest, before.edge_digest);
    assert_ne!(after.key(), before.key());
}

#[test]
fn a_missing_file_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(IndexFingerprint::of(&dir.path().join("nope.scip"), 1).is_err());
}

#[test]
fn a_directory_is_fingerprinted_by_its_path_and_mtime_without_reading_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fingerprint = IndexFingerprint::of(dir.path(), 3).expect("a directory has a fingerprint");
    assert_eq!(fingerprint.size, 0);
    assert_eq!(fingerprint.edge_digest, "");
    assert_eq!(fingerprint.resolve_epoch, 3);
    assert_eq!(fingerprint.path, dir.path().to_string_lossy());
}
