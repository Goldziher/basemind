use super::*;

fn entry_of(path: &Path) -> FileEntry {
    let live = std::fs::metadata(path).expect("metadata");
    FileEntry {
        hash_hex: String::new(),
        language: "rust".to_string(),
        size_bytes: live.len(),
        mtime: mtime_nanos(&live),
        extract_epoch: 0,
        content_key: None,
        lines: 0,
        git_oid: None,
        chunk_stamp: None,
    }
}

fn indexed(root: &Path, names: &[&str]) -> AHashMap<RelPath, FileEntry> {
    names
        .iter()
        .map(|name| (RelPath::from(*name), entry_of(&root.join(name))))
        .collect()
}

#[test]
fn an_untouched_file_does_not_differ() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn a() {}").expect("write");
    let files = indexed(dir.path(), &["a.rs"]);
    let rel = RelPath::from("a.rs");
    assert!(!differs(dir.path(), &rel, &files[&rel]));
}

#[test]
fn a_resized_file_differs() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn a() {}").expect("write");
    let files = indexed(dir.path(), &["a.rs"]);
    std::fs::write(dir.path().join("a.rs"), "fn a() {} // edited").expect("write");
    let rel = RelPath::from("a.rs");
    assert!(differs(dir.path(), &rel, &files[&rel]));
}

#[test]
fn a_file_with_another_mtime_differs_and_one_with_an_unknown_mtime_is_held_to_its_size() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn a() {}").expect("write");
    let rel = RelPath::from("a.rs");
    let mut entry = entry_of(&dir.path().join("a.rs"));
    entry.mtime += 1;
    assert!(differs(dir.path(), &rel, &entry));
    entry.mtime = 0;
    assert!(!differs(dir.path(), &rel, &entry));
}

#[test]
fn a_removed_file_or_one_under_a_replaced_directory_differs() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn a() {}").expect("write");
    let files = indexed(dir.path(), &["a.rs"]);
    let rel = RelPath::from("a.rs");
    std::fs::remove_file(dir.path().join("a.rs")).expect("remove");
    assert!(differs(dir.path(), &rel, &files[&rel]));
    // A path through a regular file fails with `NotADirectory`: the indexed file is gone.
    std::fs::write(dir.path().join("b"), "x").expect("write");
    assert!(differs(dir.path(), &RelPath::from("b/c.rs"), &files[&rel]));
}

#[test]
fn the_sample_walks_the_index_in_windows_and_wraps() {
    let dir = tempfile::tempdir().expect("tempdir");
    let names = ["a.rs", "b.rs", "c.rs"];
    for name in names {
        std::fs::write(dir.path().join(name), name).expect("write");
    }
    let files = indexed(dir.path(), &names);
    for name in names {
        std::fs::write(dir.path().join(name), format!("{name} edited")).expect("write");
    }
    let mut seen = Vec::new();
    let mut cursor = 0;
    for _ in 0..2 {
        let (drifted, next) = sample_drifted(dir.path(), &files, cursor, 2);
        assert!(drifted.len() <= 2);
        seen.extend(drifted.into_iter().map(|candidate| candidate.rel));
        cursor = next;
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 3, "two windows of two cover three files");
    assert_eq!(cursor, 0, "the cursor wrapped to the start");
}

#[test]
fn a_clean_tree_samples_no_drift_and_an_out_of_range_cursor_restarts() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn a() {}").expect("write");
    let files = indexed(dir.path(), &["a.rs"]);
    assert_eq!(sample_drifted(dir.path(), &files, 99, 8), (Vec::new(), 0));
}

#[test]
fn a_candidate_the_index_dropped_or_the_tree_matches_again_is_not_still_drifted() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn a() {}").expect("write");
    let mut files = indexed(dir.path(), &["a.rs"]);
    let rel = RelPath::from("a.rs");
    std::fs::write(dir.path().join("a.rs"), "fn a() {} // edited").expect("write");
    let candidates = [Candidate::of(&rel, &files[&rel])];
    assert!(still_drifted(dir.path(), &files, &candidates));
    files.insert(rel.clone(), entry_of(&dir.path().join("a.rs")));
    assert!(!still_drifted(dir.path(), &files, &candidates));
    files.remove(&rel);
    assert!(!still_drifted(dir.path(), &files, &candidates));
}

#[test]
fn a_candidate_rescanned_to_another_stamp_is_not_confirmed_against_the_new_edit() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn a() {}").expect("write");
    let mut files = indexed(dir.path(), &["a.rs"]);
    let rel = RelPath::from("a.rs");
    std::fs::write(dir.path().join("a.rs"), "fn a() {} // b").expect("write");
    let candidates = [Candidate::of(&rel, &files[&rel])];
    files.insert(rel.clone(), entry_of(&dir.path().join("a.rs")));
    std::fs::write(dir.path().join("a.rs"), "fn a() {} // another edit").expect("write");
    assert!(differs(dir.path(), &rel, &files[&rel]));
    assert!(!still_drifted(dir.path(), &files, &candidates));
}
