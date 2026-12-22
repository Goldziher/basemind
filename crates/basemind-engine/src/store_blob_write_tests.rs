//! The blob write path ([`write_blob_bytes`]): torn writes are never read as intact, concurrent
//! writers of one name both succeed, an intact blob is not rewritten.
//!
//! Every `Store`-level test names its blob with [`hash_hex`] and a tag no other test uses: the blob
//! namespace is shared by the whole test process.

use std::collections::BTreeMap;

use super::*;
use crate::store::{VIEW_WORKING, init_isolated_cache};

fn l1() -> FileMapL1 {
    FileMapL1 {
        schema_ver: SCHEMA_VER,
        language: "rust".to_string(),
        size_bytes: 42,
        had_errors: false,
        error_count: 0,
        symbols: Vec::new(),
        imports: Vec::new(),
        implementations: Vec::new(),
        rationale: Vec::new(),
        extract_epoch: crate::extract::EXTRACT_EPOCH,
    }
}

fn l2() -> FileMapL2 {
    FileMapL2 {
        schema_ver: SCHEMA_VER,
        language: "rust".to_string(),
        calls: Vec::new(),
        docs: Vec::new(),
    }
}

/// A 64-character blob name with the `e596` prefix and the test's own `tag`.
fn hash_hex(tag: &str) -> String {
    format!("e596{tag}{}", "0".repeat(60 - tag.len()))
}

fn open_store(dir: &Path) -> Store {
    init_isolated_cache();
    Store::open(dir, VIEW_WORKING).expect("open store")
}

/// `store` serving its blobs from `blobs_dir` alone: its own namespace, filesystem store and presence
/// cache. The process-wide blob namespace is shared by every test, and a test that plants a blob of
/// the other layout there flips the namespace's cached "holds the other layout" answer for a minute,
/// which doubles the probes of every absent-blob check, so a test that counts probes cannot use it.
#[allow(deprecated)]
fn with_private_blobs(mut store: Store, blobs_dir: &Path) -> Store {
    std::fs::create_dir_all(blobs_dir).expect("create the private blob namespace");
    store.blobs_dir = blobs_dir.to_path_buf();
    store.blobs = std::sync::Arc::new(crate::store_blob_backend::FsBlobStore::new(blobs_dir.to_path_buf()));
    store.blob_presence = crate::store_blob_presence::BlobPresence::shared(blobs_dir);
    store
}

#[test]
fn a_filemap_write_interrupted_at_any_byte_is_never_read_as_intact_and_is_repaired() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(tmp.path());
    for (tag, with_l2) in [("a001", false), ("a002", true)] {
        let hash = hash_hex(tag);
        let full = frame_filemap(&l1(), with_l2.then(l2).as_ref()).unwrap();
        let path = store.blob_path_fm_hex(&hash);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for cut in 0..full.len() {
            std::fs::write(&path, &full[..cut]).unwrap();
            assert!(
                !store.filemap_blob_is_intact(&hash),
                "a write cut at byte {cut} of {} (l2: {with_l2}) is not intact",
                full.len()
            );
            assert!(
                store.read_l1_by_hex(&hash).is_ok_and(|map| map.is_none()),
                "a write cut at byte {cut} of {} (l2: {with_l2}) reads as no map, never a prefix",
                full.len()
            );
            store
                .write_filemap_hex(&hash, &l1(), with_l2.then(l2).as_ref())
                .unwrap();
            assert!(store.filemap_blob_is_intact(&hash), "the cut at byte {cut} is repaired");
            assert_eq!(std::fs::read(&path).unwrap(), full, "the repair writes the whole blob");
        }
    }
}

#[test]
fn a_single_map_write_interrupted_at_any_byte_never_decodes_as_the_map() {
    let map: BTreeMap<String, String> = [("k".to_string(), "v".repeat(300))].into();
    let full = encode_single_map(&map).unwrap();
    let path = Path::new("cut.doc.msgpack");
    for cut in 0..full.len() {
        let decoded = decode_single_or_legacy(path, &full[..cut], BlobKind::Single)
            .map(|bytes| rmp_serde::from_slice::<BTreeMap<String, String>>(&bytes).ok());
        assert!(
            matches!(decoded, Err(_) | Ok(None)),
            "a write cut at byte {cut} of {} decoded as a map",
            full.len()
        );
    }
    let whole = decode_single_or_legacy(path, &full, BlobKind::Single).unwrap();
    assert_eq!(rmp_serde::from_slice::<BTreeMap<String, String>>(&whole).unwrap(), map);
}

#[test]
fn a_written_filemap_round_trips_through_the_direct_write() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(tmp.path());
    let hash = hash_hex("b001");

    store.write_filemap_hex(&hash, &l1(), Some(&l2())).unwrap();

    assert_eq!(store.read_l1_by_hex(&hash).unwrap(), Some(l1()));
    assert_eq!(store.read_l2_by_hex(&hash).unwrap(), Some(l2()));
    assert!(store.filemap_blob_is_intact(&hash));
    let leftovers = tmp_files_named(store.blobs_dir(), &hash);
    assert!(
        leftovers.is_empty(),
        "the direct write leaves no tmp file: {leftovers:?}"
    );
}

/// The tmp files under `blobs_dir` whose name contains `fragment`.
fn tmp_files_named(blobs_dir: &Path, fragment: &str) -> Vec<PathBuf> {
    crate::store_blob_layout::blob_files(blobs_dir)
        .unwrap()
        .into_iter()
        .filter(|file| {
            let name = file.to_string_lossy();
            name.ends_with(".tmp") && name.contains(fragment)
        })
        .collect()
}

#[test]
fn a_legacy_blob_still_reads_and_is_replaced_by_a_current_one() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(tmp.path());
    let hash = hash_hex("c001");
    let legacy_l1 = rmp_serde::to_vec_named(&l1()).unwrap();
    let mut legacy = (legacy_l1.len() as u32).to_le_bytes().to_vec();
    legacy.extend_from_slice(&legacy_l1);
    let path = store.blob_path_fm_hex(&hash);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &legacy).unwrap();

    assert_eq!(
        store.read_l1_by_hex(&hash).unwrap(),
        Some(l1()),
        "the legacy blob reads"
    );
    assert!(
        !store.filemap_blob_is_intact(&hash),
        "a legacy blob is not a current one"
    );

    store.write_filemap_hex(&hash, &l1(), Some(&l2())).unwrap();

    assert!(
        store.filemap_blob_is_intact(&hash),
        "the write replaced the legacy blob"
    );
    assert_eq!(store.read_l2_by_hex(&hash).unwrap(), Some(l2()));
}

#[test]
fn an_intact_blob_is_not_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(tmp.path());
    let hash = hash_hex("d001");
    store.write_filemap_hex(&hash, &l1(), Some(&l2())).unwrap();
    let path = store.blob_path_fm_hex(&hash);
    let before = std::fs::metadata(&path).unwrap();

    store.write_filemap_hex(&hash, &l1(), Some(&l2())).unwrap();
    store.overwrite_filemap_hex(&hash, &l1(), Some(&l2())).unwrap();

    let after = std::fs::metadata(&path).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap(), "same mtime");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(before.ino(), after.ino(), "the same file, not a renamed copy");
    }
}

#[test]
fn a_blob_with_new_bytes_replaces_the_old_one_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("ab").join("x.fm.msgpack");
    write_blob_bytes(path.clone(), b"first, longer contents").unwrap();

    write_blob_bytes(path.clone(), b"second").unwrap();

    assert_eq!(std::fs::read(&path).unwrap(), b"second");
}

#[test]
fn concurrent_writers_of_one_name_all_succeed_and_leave_a_whole_blob() {
    const WRITERS: usize = 8;
    let payloads: [Vec<u8>; 2] = [vec![7; 64 * 1024], vec![9; 3]];
    for (case, differing) in [("same", false), ("differing", true)] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ab").join(format!("{case}.fm.msgpack"));
        let barrier = std::sync::Barrier::new(WRITERS);
        let results: Vec<Result<(), StoreError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let (path, barrier) = (path.clone(), &barrier);
                    let payload = &payloads[if differing { writer % 2 } else { 0 }];
                    scope.spawn(move || {
                        barrier.wait();
                        write_blob_bytes(path, payload)
                    })
                })
                .collect();
            handles.into_iter().map(|handle| handle.join().unwrap()).collect()
        });

        assert!(
            results.iter().all(Result::is_ok),
            "{case}: every writer succeeds: {results:?}"
        );
        let written = std::fs::read(&path).unwrap();
        assert!(
            payloads.contains(&written),
            "{case}: the blob is one writer's whole bytes"
        );
        assert!(
            tmp_files_named(tmp.path(), "").is_empty(),
            "{case}: no tmp file is left"
        );
    }
}

#[test]
fn a_new_blob_costs_no_rename_and_a_replacement_costs_one() {
    use crate::store_blob_layout::counters;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("ab").join("r.fm.msgpack");
    let _ = counters::take();

    write_blob_bytes(path.clone(), b"first").unwrap();
    assert_eq!(counters::take().1, 0, "a blob absent at its name is created in place");

    write_blob_bytes(path.clone(), b"first").unwrap();
    assert_eq!(counters::take().1, 0, "identical bytes are left alone");

    write_blob_bytes(path, b"second").unwrap();
    assert_eq!(counters::take().1, 1, "differing bytes are replaced by one rename");
}

#[test]
fn a_blob_in_place_is_read_and_prefix_read_without_a_layout_probe() {
    use crate::store_blob_backend::{BlobStore, BlobTier, FsBlobStore};
    use crate::store_blob_layout::counters;
    let tmp = tempfile::tempdir().unwrap();
    let blobs = FsBlobStore::new(tmp.path().to_path_buf());
    let hash = crate::hashing::from_hex(&hash_hex("e001")).unwrap();
    blobs.put(BlobTier::FileMap, &hash, b"bytes").unwrap();
    let _ = counters::take();

    assert!(blobs.read_prefix(BlobTier::FileMap, &hash, 3).unwrap().is_some());

    assert_eq!(counters::take().0, 0, "no locate_blob probe for a blob in place");
}

#[cfg(feature = "code-search")]
#[test]
fn a_chunk_peek_of_a_blob_in_place_makes_no_layout_probe() {
    use crate::store_blob_layout::counters;
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(tmp.path());
    let hash = hash_hex("e002");
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: String::new(),
        schema_ver: SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        embedding_dim: 0,
        embedding_model: String::new(),
        chunks: Vec::new(),
        embeddings: Vec::new(),
    };
    store.write_chunks_hex(&hash, &blob).unwrap();
    let _ = counters::take();

    assert!(store.peek_chunk_state(&hash).unwrap().is_some());

    assert_eq!(counters::take().0, 0, "a peek costs the one read, no locate_blob stat");
}

/// The scanner's cold per-blob sequence (is it present, then write it) makes at most two
/// filesystem probes per blob and creates each blob once.
#[test]
fn a_cold_write_of_distinct_blobs_makes_at_most_two_probes_each() {
    const BLOBS: usize = 24;
    let tmp = tempfile::tempdir().unwrap();
    let store = with_private_blobs(open_store(tmp.path()), &tmp.path().join("blobs"));
    let hashes: Vec<String> = (0..BLOBS).map(|n| hash_hex(&format!("f{n:03}"))).collect();

    let (_, calls) = crate::fs_call_stats::isolated::measure(|| {
        for hash in &hashes {
            assert!(!store.filemap_blob_present(hash));
            store.write_filemap_hex(hash, &l1(), None).expect("write blob");
        }
    });

    assert!(
        calls.presence_probes <= 2 * BLOBS as u64,
        "{} probes for {BLOBS} blobs",
        calls.presence_probes
    );
    assert_eq!(calls.blob_creates, BLOBS as u64, "each blob is created once");
    assert_eq!(calls.blob_renames, 0);
}

/// A blob written earlier is still seen as present and intact, and writing it again changes nothing.
#[test]
fn a_blob_already_in_the_store_is_still_detected() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(tmp.path());
    let hash = hash_hex("d000");
    store.write_filemap_hex(&hash, &l1(), None).expect("write blob");

    assert!(store.filemap_blob_present(&hash));
    assert!(store.filemap_blob_is_intact(&hash));
    let (_, calls) = crate::fs_call_stats::isolated::measure(|| {
        store.write_filemap_hex(&hash, &l1(), None).expect("rewrite blob");
    });
    assert_eq!(calls.blob_creates, 0, "an intact blob is not created again");
    assert_eq!(calls.blob_renames, 0);
}
