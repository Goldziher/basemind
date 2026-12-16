use super::*;
use crate::engine::l1_cache::FileIndexView;

fn names(list: &[&str]) -> NameIndex {
    let mut sorted: Vec<&[u8]> = list.iter().map(|name| name.as_bytes()).collect();
    sorted.sort_unstable();
    sorted.dedup();
    NameIndex::from_sorted(&sorted)
}

fn matching<'a>(index: &'a NameIndex, needle: &str, cap: usize) -> Option<Vec<&'a str>> {
    let finder = memchr::memmem::Finder::new(needle.as_bytes());
    index.matching(&finder, cap).map(|found| {
        found
            .into_iter()
            .map(|name| std::str::from_utf8(name).unwrap())
            .collect()
    })
}

#[test]
fn matching_lists_each_name_holding_the_needle_once_in_byte_order() {
    let index = names(&["get", "get_user", "target", "user_get_get", "other", ""]);
    assert_eq!(
        matching(&index, "get", 10),
        Some(vec!["get", "get_user", "target", "user_get_get"])
    );
    assert_eq!(matching(&index, "get_user", 10), Some(vec!["get_user"]));
    assert_eq!(matching(&index, "absent", 10), Some(Vec::new()));
}

#[test]
fn matching_gives_up_past_its_cap_instead_of_truncating() {
    let index = names(&["aa", "ab", "ac"]);
    assert_eq!(matching(&index, "a", 3).map(|found| found.len()), Some(3));
    assert_eq!(matching(&index, "a", 2), None);
}

#[test]
fn matching_in_an_empty_list_finds_nothing() {
    assert_eq!(matching(&names(&[]), "a", 4), Some(Vec::new()));
}

fn sidecar(index: &NameIndex) -> (tempfile::TempDir, std::path::PathBuf, FileIndexView) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("term_names.bin");
    let files = FileIndexView::default();
    write(&path, &files, index).expect("write");
    (dir, path, files)
}

#[test]
fn a_written_list_reads_back_equal() {
    let index = names(&["alpha", "beta", "unicodé", "x"]);
    let (_dir, path, files) = sidecar(&index);
    assert!(is_current(&path, &files));
    assert_eq!(load(&path, &files), Some(index));
}

#[test]
fn a_missing_file_loads_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("term_names.bin");
    assert_eq!(load(&path, &FileIndexView::default()), None);
    assert!(!is_current(&path, &FileIndexView::default()));
}

#[test]
fn a_damaged_file_is_refused_at_every_byte() {
    let index = names(&["alpha", "beta"]);
    let (_dir, path, files) = sidecar(&index);
    let good = std::fs::read(&path).unwrap();
    for at in 0..good.len() {
        let mut bad = good.clone();
        bad[at] ^= 0x40;
        std::fs::write(&path, &bad).unwrap();
        assert_eq!(load(&path, &files), None, "byte {at} flipped");
    }
    for len in 0..good.len() {
        std::fs::write(&path, &good[..len]).unwrap();
        assert_eq!(load(&path, &files), None, "truncated to {len}");
    }
}

#[test]
fn a_sidecar_of_another_format_is_refused_even_when_sealed() {
    let index = names(&["alpha"]);
    let (_dir, path, files) = sidecar(&index);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.truncate(bytes.len() - DIGEST_LEN);
    bytes[MAGIC.len()] ^= 1;
    let digest = blake3::hash(&bytes);
    bytes.extend_from_slice(digest.as_bytes());
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(load(&path, &files), None);
}

#[test]
fn ends_that_do_not_close_the_blob_are_refused() {
    let blob = b"a\0bb\0";
    assert!(NameIndex::from_parts(vec![1, 4].into(), blob).is_some());
    assert_eq!(
        NameIndex::from_parts(vec![1, 3].into(), blob),
        None,
        "an end off a separator"
    );
    assert_eq!(
        NameIndex::from_parts(vec![4, 1].into(), blob),
        None,
        "ends out of order"
    );
    assert_eq!(
        NameIndex::from_parts(vec![1].into(), blob),
        None,
        "bytes after the last name"
    );
    assert_eq!(
        NameIndex::from_parts(vec![1, 4].into(), b"a\0bb\0x"),
        None,
        "trailing bytes"
    );
}
