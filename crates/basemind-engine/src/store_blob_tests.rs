use super::*;
use crate::store::{VIEW_WORKING, init_isolated_cache};

fn sample_l1() -> FileMapL1 {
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

fn sample_l2() -> FileMapL2 {
    FileMapL2 {
        schema_ver: SCHEMA_VER,
        language: "rust".to_string(),
        calls: Vec::new(),
        docs: Vec::new(),
    }
}

#[test]
fn filemap_frame_round_trips_both_tiers() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "a".repeat(64);

    store
        .write_filemap_hex(&hash_hex, &sample_l1(), Some(&sample_l2()))
        .expect("write combined frame");

    let l1 = store.read_l1_by_hex(&hash_hex).expect("read l1");
    assert_eq!(l1.map(|m| m.size_bytes), Some(42), "L1 slice round-trips");
    let l2 = store.read_l2_by_hex(&hash_hex).expect("read l2");
    assert_eq!(l2.map(|m| m.language), Some("rust".to_string()), "L2 present");
}

#[test]
fn filemap_frame_l1_only_reads_back_no_l2() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "b".repeat(64);

    store
        .write_filemap_hex(&hash_hex, &sample_l1(), None)
        .expect("write L1-only frame");

    assert!(
        store.read_l1_by_hex(&hash_hex).expect("read l1").is_some(),
        "L1 present in an L1-only frame"
    );
    assert!(
        store.read_l2_by_hex(&hash_hex).expect("read l2").is_none(),
        "L2 absent in an L1-only frame (escalation will extract on demand)"
    );
}

#[test]
fn new_filemap_blobs_use_a_compressed_self_describing_envelope() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "c".repeat(64);
    let mut l1 = sample_l1();
    l1.language = "rust".repeat(1_024);

    store
        .write_filemap_hex(&hash_hex, &l1, Some(&sample_l2()))
        .expect("write compressed filemap");

    let path = store.blob_path_fm_hex(&hash_hex);
    let persisted = std::fs::read(&path).expect("read persisted filemap");
    let legacy = {
        let l1_bytes = rmp_serde::to_vec_named(&l1).expect("serialize legacy L1");
        let l2_bytes = rmp_serde::to_vec_named(&sample_l2()).expect("serialize legacy L2");
        let mut bytes = Vec::with_capacity(4 + l1_bytes.len() + l2_bytes.len());
        bytes.extend_from_slice(&(l1_bytes.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&l1_bytes);
        bytes.extend_from_slice(&l2_bytes);
        bytes
    };

    assert_eq!(&persisted[..4], b"BMB1", "new blobs carry the envelope magic");
    assert!(
        persisted.len() < legacy.len(),
        "repetitive filemap payload should be smaller after compression"
    );
    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap(), Some(l1));
    assert_eq!(store.read_l2_by_hex(&hash_hex).unwrap(), Some(sample_l2()));
}

#[test]
fn legacy_uncompressed_filemap_blobs_remain_readable() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "f".repeat(64);
    let l1 = sample_l1();
    let l2 = sample_l2();
    let l1_bytes = rmp_serde::to_vec_named(&l1).expect("serialize legacy L1");
    let l2_bytes = rmp_serde::to_vec_named(&l2).expect("serialize legacy L2");
    let mut legacy = Vec::with_capacity(4 + l1_bytes.len() + l2_bytes.len());
    legacy.extend_from_slice(&(l1_bytes.len() as u32).to_le_bytes());
    legacy.extend_from_slice(&l1_bytes);
    legacy.extend_from_slice(&l2_bytes);
    plant(&store.blob_path_fm_hex(&hash_hex), &legacy);

    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap(), Some(l1));
    assert_eq!(store.read_l2_by_hex(&hash_hex).unwrap(), Some(l2));
}

#[test]
fn filemap_l1_read_does_not_decompress_a_corrupt_l2_frame() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "2".repeat(64);
    let l1 = sample_l1();
    store
        .write_filemap_hex(&hash_hex, &l1, Some(&sample_l2()))
        .expect("write compressed filemap");

    let path = store.blob_path_fm_hex(&hash_hex);
    let mut persisted = std::fs::read(&path).expect("read filemap bytes");
    let last = persisted.last_mut().expect("L2 compressed frame present");
    *last ^= 0xff;
    std::fs::write(&path, persisted).expect("corrupt only L2 frame");

    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap(), Some(l1));
    assert!(
        store.read_l2_by_hex(&hash_hex).is_err(),
        "corrupt L2 must fail when requested"
    );
}

#[test]
fn writing_a_current_filemap_repairs_a_corrupt_compressed_payload() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "5".repeat(64);
    let l1 = sample_l1();
    let l2 = sample_l2();
    store
        .write_filemap_hex(&hash_hex, &l1, Some(&l2))
        .expect("write filemap");

    let path = store.blob_path_fm_hex(&hash_hex);
    let mut persisted = std::fs::read(&path).expect("read filemap bytes");
    persisted[FILEMAP_HEADER_LEN] ^= 0xff;
    std::fs::write(&path, persisted).expect("corrupt compressed L1");

    store
        .write_filemap_hex(&hash_hex, &l1, Some(&l2))
        .expect("repair corrupt filemap");
    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap(), Some(l1));
    assert_eq!(store.read_l2_by_hex(&hash_hex).unwrap(), Some(l2));
}

#[test]
fn resolved_blob_round_trips_and_missing_reads_none() {
    use crate::intel::model::{ExportEdge, FileResolvedRefs, ImportEdge, ResolvedEdge};
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "d".repeat(64);

    let mut refs = FileResolvedRefs::new("typescript");
    refs.intra.push(ResolvedEdge {
        use_start: 40,
        use_end: 43,
        def_start: 4,
        def_end: 7,
    });
    refs.imports.push(ImportEdge {
        local: "foo".to_string(),
        specifier: "./bar".to_string(),
        imported: Some("baz".to_string()),
        is_type: false,
        local_start: 9,
        module_only: false,
    });
    refs.exports.push(ExportEdge {
        name: "alpha".to_string(),
        name_start: 20,
    });

    store.write_resolved_hex(&hash_hex, &refs).expect("write resolved blob");
    let persisted = std::fs::read(store.blob_path_rref_hex(&hash_hex)).expect("read resolved blob bytes");
    assert_eq!(
        &persisted[..4],
        b"BMB1",
        "new single-map blobs carry the envelope magic"
    );
    let read = store.read_resolved_by_hex(&hash_hex).expect("read resolved blob");
    assert_eq!(read.as_ref(), Some(&refs), "resolution blob round-trips exactly");

    // What the component refresh does: the next pass must miss, so it recomputes the facts.
    store.forget_resolved(&hash_hex).expect("drop the cached facts");
    assert!(!store.blob_path_rref_hex(&hash_hex).exists(), "the blob is gone");
    assert_eq!(
        store.read_resolved_by_hex(&hash_hex).expect("read after forgetting"),
        None,
        "forgotten facts read back as absent"
    );
    store
        .forget_resolved(&hash_hex)
        .expect("a blob that is already gone is not an error");

    // A blob that is present but cannot be removed is an error, never a silent miss: the pass it
    // serves would read the facts it was meant to replace and change nothing. ~keep
    std::fs::create_dir(store.blob_path_rref_hex(&hash_hex)).expect("block the blob path");
    assert!(
        store.forget_resolved(&hash_hex).is_err(),
        "a blob that cannot be dropped is an error"
    );
    std::fs::remove_dir(store.blob_path_rref_hex(&hash_hex)).expect("unblock the blob path");

    let missing = store.read_resolved_by_hex(&"e".repeat(64)).expect("read missing");
    assert_eq!(missing, None, "absent resolution blob reads back as None");
}

#[test]
fn legacy_uncompressed_single_map_blobs_remain_readable() {
    use crate::intel::model::FileResolvedRefs;

    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "1".repeat(64);
    let refs = FileResolvedRefs::new("rust");
    let legacy = rmp_serde::to_vec_named(&refs).expect("serialize legacy blob");
    plant(&store.blob_path_rref_hex(&hash_hex), &legacy);

    assert_eq!(store.read_resolved_by_hex(&hash_hex).unwrap(), Some(refs));
}

/// A resolution blob from an older resolver epoch reads as absent, and the resolve pass's rewrite
/// replaces it although its schema is current.
#[test]
fn a_resolution_blob_from_an_older_epoch_reads_as_absent_until_rewritten() {
    use crate::intel::model::{FileResolvedRefs, RESOLVE_EPOCH};

    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "7".repeat(64);
    let mut stale = FileResolvedRefs::new("typescript");
    stale.resolve_epoch = RESOLVE_EPOCH - 1;
    store.write_resolved_hex(&hash_hex, &stale).expect("write stale blob");
    assert_eq!(store.read_resolved_by_hex(&hash_hex).unwrap(), None);

    let fresh = FileResolvedRefs::new("typescript");
    store.write_resolved_hex(&hash_hex, &fresh).expect("rewrite blob");
    assert_eq!(store.read_resolved_by_hex(&hash_hex).unwrap(), Some(fresh));
}

#[test]
fn writing_a_current_single_map_repairs_a_corrupt_compressed_payload() {
    use crate::intel::model::FileResolvedRefs;

    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "6".repeat(64);
    let refs = FileResolvedRefs::new("rust");
    store.write_resolved_hex(&hash_hex, &refs).expect("write resolved blob");

    let path = store.blob_path_rref_hex(&hash_hex);
    let mut persisted = std::fs::read(&path).expect("read resolved bytes");
    persisted[SINGLE_HEADER_LEN] ^= 0xff;
    std::fs::write(&path, persisted).expect("corrupt compressed payload");

    store.write_resolved_hex(&hash_hex, &refs).expect("repair corrupt blob");
    assert_eq!(store.read_resolved_by_hex(&hash_hex).unwrap(), Some(refs));
}

#[cfg(feature = "code-search")]
#[test]
fn legacy_uncompressed_chunk_blobs_remain_readable_and_peekable() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "4".repeat(64);
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: String::new(),
        schema_ver: SCHEMA_VER,
        extract_epoch: 0,
        embedding_dim: 768,
        embedding_model: "balanced".to_string(),
        chunks: Vec::new(),
        embeddings: Vec::new(),
    };
    let legacy = rmp_serde::to_vec_named(&blob).expect("serialize legacy chunk blob");
    plant(&store.blob_path_chunk_hex(&hash_hex), &legacy);

    assert_eq!(store.read_chunks_by_hex(&hash_hex).unwrap(), Some(blob));
    let peek = store.peek_chunk_state(&hash_hex).unwrap().expect("legacy chunk peek");
    assert_eq!(peek.extract_epoch, 0);
    assert_eq!(peek.embedding_dim, 768);
    assert_eq!(peek.embedding_model, "balanced");
    assert_eq!(peek.chunks.len(), 0);
    assert_eq!(peek.embeddings.len(), 0);
}

#[cfg(feature = "code-search")]
#[test]
fn chunk_peek_reads_plain_metadata_without_decompressing_payload() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "3".repeat(64);
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: String::new(),
        schema_ver: SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        embedding_dim: 768,
        embedding_model: "balanced".to_string(),
        chunks: Vec::new(),
        embeddings: Vec::new(),
    };
    store.write_chunks_hex(&hash_hex, &blob).expect("write chunk blob");

    let path = store.blob_path_chunk_hex(&hash_hex);
    let mut persisted = std::fs::read(&path).expect("read chunk blob bytes");
    *persisted.last_mut().expect("compressed payload present") ^= 0xff;
    std::fs::write(&path, persisted).expect("corrupt compressed chunk payload");

    let peek = store
        .peek_chunk_state(&hash_hex)
        .expect("plain chunk metadata remains readable")
        .expect("chunk peek present");
    assert_eq!(
        peek.extract_epoch,
        crate::extract::EXTRACT_EPOCH,
        "the epoch is in the plain header"
    );
    assert_eq!(peek.embedding_dim, 768);
    assert_eq!(peek.embedding_model, "balanced");
    assert_eq!(peek.chunks.len(), 0);
    assert_eq!(peek.embeddings.len(), 0);
    assert!(
        store.read_chunks_by_hex(&hash_hex).is_err(),
        "full read must observe corruption"
    );
}

/// A chunk whose text is pseudo-random (so zstd cannot shrink it away), to force a large payload.
#[cfg(feature = "code-search")]
fn noisy_chunk(i: u32) -> crate::chunk::CodeChunk {
    let mut x = i.wrapping_mul(2_654_435_761).wrapping_add(1);
    let text: String = (0..64)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            char::from(b'a' + (x % 26) as u8)
        })
        .collect();
    crate::chunk::CodeChunk {
        chunk_id: format!("h:{i}"),
        path: "a.rs".to_string(),
        lang: "rust".to_string(),
        kind: None,
        symbol: None,
        signature: None,
        doc: None,
        byte_start: 0,
        byte_end: 64,
        line_start: 1,
        line_end: 1,
        searchable_text: text.clone(),
        text,
    }
}

#[cfg(feature = "code-search")]
#[test]
fn chunk_peek_prefix_read_recovers_digest_and_counts_with_large_payload() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "5".repeat(64);
    let digest = "d".repeat(crate::config::rules::DIGEST_LEN);
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: digest.clone(),
        schema_ver: SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        embedding_dim: 4,
        embedding_model: "balanced".to_string(),
        chunks: (0..200).map(noisy_chunk).collect(),
        embeddings: (0..200).map(|i| vec![i as f32; 4]).collect(),
    };
    store.write_chunks_hex(&hash_hex, &blob).expect("write chunk blob");
    assert!(
        std::fs::metadata(store.blob_path_chunk_hex(&hash_hex)).unwrap().len() > 2_000,
        "payload must dwarf the header so a prefix read is distinguishable from a whole read"
    );

    let peek = store.peek_chunk_state(&hash_hex).unwrap().expect("peek present");
    assert_eq!(peek.config_digest, digest);
    assert_eq!(peek.extract_epoch, crate::extract::EXTRACT_EPOCH);
    assert_eq!(peek.chunks.len(), 200);
    assert_eq!(peek.embeddings.len(), 200);
    assert_eq!(store.read_chunks_by_hex(&hash_hex).unwrap(), Some(blob));
}

/// An unchanged file's check peeks its sidecar once per file: the header, model name and digest
/// come in one `read`, where the header alone used to cost one and the rest of it another.
#[cfg(feature = "code-search")]
#[test]
fn a_chunk_peek_reads_the_sidecar_header_with_one_read() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "6".repeat(64);
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: "d".repeat(crate::config::rules::DIGEST_LEN),
        schema_ver: SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        embedding_dim: 4,
        embedding_model: "balanced".to_string(),
        chunks: (0..50).map(noisy_chunk).collect(),
        embeddings: (0..50).map(|i| vec![i as f32; 4]).collect(),
    };
    store.write_chunks_hex(&hash_hex, &blob).expect("write chunk blob");
    let before = CHUNK_PEEK_READS.with(std::cell::Cell::get);

    let peek = store.peek_chunk_state(&hash_hex).unwrap().expect("peek present");

    assert_eq!(CHUNK_PEEK_READS.with(std::cell::Cell::get) - before, 1);
    assert_eq!(peek.embedding_model, "balanced");
    assert_eq!(peek.config_digest, blob.config_digest);
    assert_eq!(peek.chunks.len(), 50);
}

/// A model name longer than the first read still peeks whole, with a second read for the rest.
#[cfg(feature = "code-search")]
#[test]
fn a_chunk_peek_with_a_model_name_past_the_first_read_still_decodes() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "4".repeat(64);
    let model = "m".repeat(CHUNK_PEEK_READ_LEN + 40);
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: "e".repeat(crate::config::rules::DIGEST_LEN),
        schema_ver: SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        embedding_dim: 4,
        embedding_model: model.clone(),
        chunks: (0..3).map(noisy_chunk).collect(),
        embeddings: (0..3).map(|i| vec![i as f32; 4]).collect(),
    };
    store.write_chunks_hex(&hash_hex, &blob).expect("write chunk blob");
    let before = CHUNK_PEEK_READS.with(std::cell::Cell::get);

    let peek = store.peek_chunk_state(&hash_hex).unwrap().expect("peek present");

    assert_eq!(CHUNK_PEEK_READS.with(std::cell::Cell::get) - before, 2);
    assert_eq!(peek.embedding_model, model);
    assert_eq!(peek.config_digest, blob.config_digest);
}

/// The unchanged-document check asks the presence cache, so a document already listed costs no
/// filesystem probe.
#[cfg(feature = "documents")]
#[test]
fn a_store_reports_doc_blob_presence_through_its_cache() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("9c{}", "5".repeat(62));
    assert!(!store.doc_blob_present(&hash_hex));
    plant(
        &crate::store_blob_layout::blob_path(store.blobs_dir(), &hash_hex, DOC_SUFFIX),
        b"x",
    );
    store.blob_presence.invalidate();
    assert!(store.doc_blob_present(&hash_hex), "a blob on disk is found");

    let probes = store.blob_presence.filesystem_probes();
    for _ in 0..3 {
        assert!(store.doc_blob_present(&hash_hex));
    }

    assert_eq!(
        store.blob_presence.filesystem_probes(),
        probes,
        "a listed blob costs no probe"
    );
}

/// A chunk envelope as written before the header carried the extract epoch: kind `Chunk`, a 28-byte
/// fixed header, and a payload without the field.
#[cfg(feature = "code-search")]
fn pre_epoch_chunk_envelope(blob: &crate::chunk::CodeChunkBlob) -> Vec<u8> {
    let bytes = rmp_serde::to_vec_named(blob).unwrap();
    let compressed = compress_payload(&bytes).unwrap();
    let model = blob.embedding_model.as_bytes();
    let mut out = Vec::new();
    encode_prefix(BlobKind::Chunk, blob.schema_ver, &mut out);
    out.extend_from_slice(&checked_u32_len(bytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&checked_u32_len(compressed.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&blob.embedding_dim.to_le_bytes());
    out.extend_from_slice(&u16::try_from(model.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&checked_u32_len(blob.chunks.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&checked_u32_len(blob.embeddings.len()).unwrap().to_le_bytes());
    out.extend_from_slice(model);
    out.extend_from_slice(chunk_digest_region(&blob.config_digest));
    out.extend_from_slice(&compressed);
    out
}

/// A sidecar written before the chunk header carried the extract epoch must read as epoch 0, so the
/// scanner re-chunks it, and must not be an error, which would drop it as damaged.
#[cfg(feature = "code-search")]
#[test]
fn a_chunk_envelope_without_an_epoch_reads_as_epoch_zero() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "7".repeat(64);
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: "d".repeat(crate::config::rules::DIGEST_LEN),
        schema_ver: SCHEMA_VER,
        extract_epoch: 0,
        embedding_dim: 4,
        embedding_model: "balanced".to_string(),
        chunks: (0..3).map(noisy_chunk).collect(),
        embeddings: (0..3).map(|i| vec![i as f32; 4]).collect(),
    };
    plant(&store.blob_path_chunk_hex(&hash_hex), &pre_epoch_chunk_envelope(&blob));

    let peek = store.peek_chunk_state(&hash_hex).unwrap().expect("peek present");
    assert_eq!(peek.extract_epoch, 0, "no epoch in the header reads as stale");
    assert_eq!(peek.config_digest, blob.config_digest);
    assert_eq!(peek.chunks.len(), 3);
    assert_eq!(store.read_chunks_by_hex(&hash_hex).unwrap(), Some(blob));
}

/// The writer stamps the epoch, and a stamped sidecar round-trips with it in the header and payload.
#[cfg(feature = "code-search")]
#[test]
fn a_written_chunk_sidecar_carries_its_extract_epoch() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = "8".repeat(64);
    let blob = crate::chunk::CodeChunkBlob {
        config_digest: String::new(),
        schema_ver: SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        embedding_dim: 0,
        embedding_model: String::new(),
        chunks: (0..2).map(noisy_chunk).collect(),
        embeddings: Vec::new(),
    };
    store.write_chunks_hex(&hash_hex, &blob).expect("write chunk blob");

    let peek = store.peek_chunk_state(&hash_hex).unwrap().expect("peek present");
    assert_eq!(peek.extract_epoch, crate::extract::EXTRACT_EPOCH);
    assert_eq!(peek.chunks.len(), 2);
    assert_eq!(store.read_chunks_by_hex(&hash_hex).unwrap(), Some(blob));
}

#[test]
fn has_l2_reads_the_tier_from_the_header() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let (with, without, absent) = ("9a".repeat(32), "9b".repeat(32), "9c".repeat(32));
    store
        .write_filemap_hex(&with, &sample_l1(), Some(&sample_l2()))
        .expect("write");
    store.write_filemap_hex(&without, &sample_l1(), None).expect("write");
    assert!(store.has_l2_by_hex(&with));
    assert!(!store.has_l2_by_hex(&without));
    assert!(!store.has_l2_by_hex(&absent));
}

/// Write `bytes` at `path`, creating the blob's bucket directory first.
fn plant(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("a blob has a bucket")).expect("create the bucket");
    std::fs::write(path, bytes).expect("plant the blob");
}

const FM: &str = ".fm.msgpack";

#[test]
fn a_written_blob_lands_in_the_layout_of_its_namespace() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("ab{}", "c".repeat(62));

    store.write_filemap_hex(&hash_hex, &sample_l1(), None).expect("write");

    let expected = crate::store_blob_layout::blob_path(store.blobs_dir(), &hash_hex, FM);
    assert_eq!(store.blob_path_fm_hex(&hash_hex), expected);
    assert!(expected.is_file(), "the blob is in place");
    assert!(
        !crate::store_blob_layout::displaced_blob_path(store.blobs_dir(), &hash_hex, FM).exists(),
        "nothing is written in the other layout"
    );
}

#[test]
fn a_blob_of_the_other_layout_is_read_and_moved_into_place() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("0f{}", "1".repeat(62));
    let displaced = crate::store_blob_layout::displaced_blob_path(store.blobs_dir(), &hash_hex, FM);
    plant(
        &displaced,
        &crate::store_blob::frame_filemap(&sample_l1(), Some(&sample_l2())).unwrap(),
    );

    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap(), Some(sample_l1()));

    assert!(!displaced.exists(), "the displaced blob moved");
    assert!(
        crate::store_blob_layout::blob_path(store.blobs_dir(), &hash_hex, FM).is_file(),
        "into place"
    );
    assert_eq!(
        store.read_l2_by_hex(&hash_hex).unwrap(),
        Some(sample_l2()),
        "and still reads whole"
    );
}

#[test]
fn a_blob_written_beside_a_displaced_one_is_the_copy_every_read_finds() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("7e{}", "2".repeat(62));
    let displaced = crate::store_blob_layout::displaced_blob_path(store.blobs_dir(), &hash_hex, FM);
    plant(&displaced, b"stale");

    store
        .overwrite_filemap_hex(&hash_hex, &sample_l1(), None)
        .expect("overwrite");

    let placed = crate::store_blob_layout::blob_path(store.blobs_dir(), &hash_hex, FM);
    assert!(placed.is_file(), "the write goes straight to the layout in place");
    assert!(
        crate::store_blob_layout::is_displaced_twin(store.blobs_dir(), &displaced, &hash_hex, FM),
        "a stale copy in the other layout is a twin a sweep reaps"
    );
    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap(), Some(sample_l1()));
}

#[test]
fn a_missing_blob_reads_as_none_in_every_tier_without_creating_anything() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("c3{}", "4".repeat(62));

    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap(), None);
    assert_eq!(store.read_l2_by_hex(&hash_hex).unwrap(), None);
    assert_eq!(store.read_resolved_by_hex(&hash_hex).unwrap(), None);
    assert!(!store.has_l2_by_hex(&hash_hex));
    assert!(!store.filemap_blob_is_intact(&hash_hex));
    assert!(
        crate::store_blob_layout::with_located(store.blobs_dir(), &hash_hex, FM, |path| std::fs::read(path))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    );
    assert!(!crate::store_blob_layout::blob_path(store.blobs_dir(), &hash_hex, FM).exists());
}

#[test]
fn a_blob_of_the_other_layout_is_intact_and_has_its_l2_tier() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("5d{}", "6".repeat(62));
    let displaced = crate::store_blob_layout::displaced_blob_path(store.blobs_dir(), &hash_hex, FM);
    plant(
        &displaced,
        &crate::store_blob::frame_filemap(&sample_l1(), Some(&sample_l2())).unwrap(),
    );

    assert!(store.filemap_blob_is_intact(&hash_hex));
    assert!(!displaced.exists(), "the check moved it into place");
    assert!(store.has_l2_by_hex(&hash_hex));
}

#[test]
fn a_store_reports_blob_presence_through_its_cache_and_sees_its_own_writes() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("9a{}", "5".repeat(62));
    assert!(!store.filemap_blob_present(&hash_hex));

    store.write_filemap_hex(&hash_hex, &sample_l1(), None).unwrap();

    assert!(store.filemap_blob_present(&hash_hex));
    assert_eq!(
        store.filemap_blob_present(&hash_hex),
        store.blob_path_fm_hex(&hash_hex).exists(),
        "the cached answer equals the uncached one"
    );
    let probes = store.blob_presence.filesystem_probes();
    assert!(store.filemap_blob_present(&hash_hex));
    assert_eq!(
        store.blob_presence.filesystem_probes(),
        probes,
        "a present blob costs no probe"
    );
}

#[test]
fn a_torn_filemap_blob_is_present_but_not_intact() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("9b{}", "5".repeat(62));
    store.write_filemap_hex(&hash_hex, &sample_l1(), None).unwrap();
    assert!(store.filemap_blob_is_intact(&hash_hex));

    let path = store.blob_path_fm_hex(&hash_hex);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();

    assert!(
        store.filemap_blob_present(&hash_hex),
        "presence says only that the file exists"
    );
    assert!(
        !store.filemap_blob_is_intact(&hash_hex),
        "the guard still reads and rejects it"
    );
}

#[test]
fn a_blob_in_place_is_read_and_a_blob_of_the_other_layout_is_moved_then_read() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path(), VIEW_WORKING).expect("open store");
    let hash_hex = format!("9c{}", "5".repeat(62));
    store.write_filemap_hex(&hash_hex, &sample_l1(), None).unwrap();
    let placed = crate::store_blob_layout::blob_path(store.blobs_dir(), &hash_hex, ".fm.msgpack");
    let displaced = crate::store_blob_layout::displaced_blob_path(store.blobs_dir(), &hash_hex, ".fm.msgpack");

    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap().map(|m| m.size_bytes), Some(42));

    std::fs::create_dir_all(displaced.parent().unwrap()).unwrap();
    std::fs::rename(&placed, &displaced).unwrap();
    assert_eq!(store.read_l1_by_hex(&hash_hex).unwrap().map(|m| m.size_bytes), Some(42));
    assert!(placed.is_file(), "the read moved the blob into place");
    assert!(!displaced.exists());
}

#[cfg(feature = "test-support")]
#[test]
fn a_store_over_a_memory_blob_store_reads_only_what_that_store_holds() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().unwrap();
    let memory = std::sync::Arc::new(crate::store_blob_backend::MemoryBlobStore::new());
    let store = Store::open(tmp.path(), VIEW_WORKING)
        .expect("open store")
        .with_blob_store(memory.clone());
    let hash_hex = "c".repeat(64);
    let hash = hashing::from_hex(&hash_hex).expect("a 64-digit hash");

    assert!(
        store.read_l1_by_hex(&hash_hex).expect("read l1").is_none(),
        "nothing yet"
    );
    assert!(!store.filemap_blob_present(&hash_hex));

    let bytes = frame_filemap(&sample_l1(), Some(&sample_l2())).expect("frame");
    memory.put(BlobTier::FileMap, &hash, &bytes).expect("put");

    assert_eq!(
        store.read_l1_by_hex(&hash_hex).expect("read l1").map(|m| m.size_bytes),
        Some(42)
    );
    assert!(store.read_l2_by_hex(&hash_hex).expect("read l2").is_some());
    assert!(store.has_l2_by_hex(&hash_hex));
    assert!(store.filemap_blob_present(&hash_hex));
    assert!(store.filemap_blob_is_intact(&hash_hex));
    assert!(
        !store.blobs_dir().join(format!("{hash_hex}.fm.msgpack")).exists(),
        "the filesystem namespace was never consulted"
    );
}
