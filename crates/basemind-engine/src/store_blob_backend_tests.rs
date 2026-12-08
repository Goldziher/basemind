use super::*;
use crate::hashing::hash_bytes;

fn hash(seed: &str) -> Hash {
    hash_bytes(seed.as_bytes())
}

/// The behaviour every [`BlobStore`] has, run over each implementation.
fn exercise(store: &dyn BlobStore) {
    let (a, b) = (hash("a"), hash("b"));
    assert_eq!(store.get(BlobTier::Doc, &a).unwrap(), None);
    assert!(!store.contains(BlobTier::Doc, &a).unwrap());

    store.put(BlobTier::Doc, &a, b"one").unwrap();
    store.put(BlobTier::Doc, &a, b"one").unwrap();
    assert_eq!(store.get(BlobTier::Doc, &a).unwrap().as_deref(), Some(&b"one"[..]));
    assert!(store.contains(BlobTier::Doc, &a).unwrap());
    assert!(
        !store.contains(BlobTier::FileMap, &a).unwrap(),
        "tiers are separate keys"
    );

    store.put(BlobTier::Doc, &a, b"three").unwrap();
    assert_eq!(store.get(BlobTier::Doc, &a).unwrap().as_deref(), Some(&b"three"[..]));

    store.put(BlobTier::Doc, &b, b"bb").unwrap();
    store.put(BlobTier::FileMap, &b, b"fm").unwrap();
    let mut listed: Vec<(Hash, u64)> = store
        .list(BlobTier::Doc)
        .map(|entry| entry.map(|entry| (entry.hash, entry.size)))
        .collect::<Result<_, _>>()
        .unwrap();
    listed.sort();
    let mut expected = vec![(a, 5), (b, 2)];
    expected.sort();
    assert_eq!(listed, expected);

    store.touch(BlobTier::Doc, &b).unwrap();
    assert!(
        store.touch(BlobTier::Doc, &a).is_ok(),
        "touching a present blob succeeds"
    );
    store.delete(BlobTier::Doc, &a).unwrap();
    store.delete(BlobTier::Doc, &a).unwrap();
    assert!(store.touch(BlobTier::Doc, &a).is_err(), "touching an absent blob fails");
    assert!(!store.contains(BlobTier::Doc, &a).unwrap());
    assert!(store.contains(BlobTier::Doc, &b).unwrap());
}

#[test]
fn the_filesystem_store_keeps_blobs_by_tier_and_hash() {
    let dir = tempfile::tempdir().unwrap();
    exercise(&FsBlobStore::new(dir.path()));
}

#[cfg(feature = "test-support")]
#[test]
fn the_memory_store_behaves_like_the_filesystem_store() {
    exercise(&MemoryBlobStore::new());
}

#[test]
fn the_filesystem_store_writes_the_documented_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = FsBlobStore::new(dir.path());
    let h = hash("layout");
    store.put(BlobTier::Rref, &h, b"x").unwrap();
    let expected = crate::store_blob_layout::blob_path(dir.path(), &hex(&h), ".rref.msgpack");
    assert_eq!(std::fs::read(expected).unwrap(), b"x");
}

#[test]
fn a_put_leaves_no_temporary_file_visible_to_list() {
    let dir = tempfile::tempdir().unwrap();
    let store = FsBlobStore::new(dir.path());
    let h = hash("tmp");
    store.put(BlobTier::Chunk, &h, b"x").unwrap();
    let stray = crate::store_blob_layout::blob_path(dir.path(), &hex(&h), ".chunk.msgpack.123.tmp");
    std::fs::write(stray, b"partial").unwrap();
    let listed: Vec<_> = store.list(BlobTier::Chunk).collect::<Result<_, _>>().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].hash, h);
}

/// The trait's promise that `get` hides a `put` a writer never finished, exercised through
/// `BlobStore`'s own methods: a process killed mid-`put` leaves a strict prefix at the blob's final
/// name, because the scanner writes there directly rather than staging a temporary file.
#[test]
fn a_put_that_died_midway_is_never_served_as_a_blob() {
    let map: std::collections::BTreeMap<String, String> = [("k".to_string(), "v".repeat(200))].into();
    let whole = crate::store_blob::encode_single_map(&map).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = FsBlobStore::new(dir.path());
    let h = hash("torn");
    let path = crate::store_blob_layout::blob_path(dir.path(), &hex(&h), BlobTier::Doc.suffix());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    for cut in 0..whole.len() {
        std::fs::write(&path, &whole[..cut]).unwrap();
        assert_eq!(
            store.get(BlobTier::Doc, &h).unwrap(),
            None,
            "a put cut at byte {cut} of {} is served as a blob",
            whole.len()
        );
    }

    store.put(BlobTier::Doc, &h, &whole).unwrap();
    assert_eq!(store.get(BlobTier::Doc, &h).unwrap().as_deref(), Some(&whole[..]));
}

#[test]
fn listing_a_missing_directory_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let store = FsBlobStore::new(dir.path().join("absent"));
    assert_eq!(store.list(BlobTier::Doc).count(), 0);
}

#[test]
fn file_names_parse_to_their_tier_and_hash() {
    let h = hash("name");
    for tier in BlobTier::ALL {
        let name = format!("{}{}", hex(&h), tier.suffix());
        assert_eq!(BlobTier::parse_file_name(&name), Some((tier, h)), "{name}");
    }
    let bad = [
        String::new(),
        "abc.fm.msgpack".to_string(),
        format!("{}.fm.msgpack.1.tmp", hex(&h)),
        format!("{}.other.msgpack", hex(&h)),
        format!("{}.fm.msgpack", hex(&h).to_uppercase()),
    ];
    for name in &bad {
        assert_eq!(BlobTier::parse_file_name(name), None, "{name}");
    }
}

#[test]
fn a_file_name_with_an_uppercase_hash_names_no_blob() {
    let h = hash("name");
    for tier in BlobTier::ALL {
        let name = format!("{}{}", hex(&h).to_uppercase(), tier.suffix());
        assert_eq!(BlobTier::parse_file_name(&name), None, "{name}");
    }
}

#[test]
fn a_delete_removes_a_copy_left_in_the_other_layout() {
    let dir = tempfile::tempdir().unwrap();
    let store = FsBlobStore::new(dir.path());
    let h = hash("twin");
    store.put(BlobTier::Doc, &h, b"x").unwrap();
    let twin = crate::store_blob_layout::displaced_blob_path(dir.path(), &hex(&h), BlobTier::Doc.suffix());
    std::fs::create_dir_all(twin.parent().unwrap()).unwrap();
    std::fs::write(&twin, b"x").unwrap();

    store.delete(BlobTier::Doc, &h).unwrap();

    assert!(!twin.exists());
    assert!(!store.contains(BlobTier::Doc, &h).unwrap());
    assert_eq!(store.get(BlobTier::Doc, &h).unwrap(), None);
}
