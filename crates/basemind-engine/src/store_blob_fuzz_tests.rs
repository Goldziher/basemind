//! Properties of the blob envelope codecs and the torn-blob checks: a prefix of a whole blob is never
//! taken for a whole one, no byte string makes a decoder panic, and an envelope decodes to the value
//! that was written.

use std::path::Path;

use proptest::prelude::*;

use super::*;

const MAGIC: &[u8; 4] = b"BMB1";
/// Bound for the length fields of a generated envelope: an honest-looking length keeps the decoder
/// from sizing a decompression buffer off a random `u32`.
const LEN_BOUND: u32 = 1 << 16;

fn blob() -> &'static Path {
    Path::new("fuzz.blob")
}

fn sample_l1(language: String) -> FileMapL1 {
    FileMapL1 {
        schema_ver: SCHEMA_VER,
        language,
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

fn sample_l2(language: String) -> FileMapL2 {
    FileMapL2 {
        schema_ver: SCHEMA_VER,
        language,
        calls: Vec::new(),
        docs: Vec::new(),
    }
}

/// Bytes that start like an envelope (the magic, a codec, a kind and a schema) and then say anything,
/// with the uncompressed-length fields bounded.
fn envelope_like() -> impl Strategy<Value = Vec<u8>> {
    (
        prop::sample::select(vec![0u8, 1, 1, 1, 2]),
        0u8..7,
        any::<u16>(),
        prop::collection::vec(any::<u8>(), 0..600),
    )
        .prop_map(|(codec, kind, schema, mut tail)| {
            let mut bytes = MAGIC.to_vec();
            bytes.push(codec);
            bytes.push(kind);
            bytes.extend_from_slice(&schema.to_le_bytes());
            bytes.append(&mut tail);
            for at in [8usize, 16] {
                if let Some(field) = bytes.get_mut(at..at + 4) {
                    let bounded = u32::from_le_bytes([field[0], field[1], field[2], field[3]]) % LEN_BOUND;
                    field.copy_from_slice(&bounded.to_le_bytes());
                }
            }
            bytes
        })
}

fn arbitrary_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![prop::collection::vec(any::<u8>(), 0..600), envelope_like()]
}

proptest! {
    #[test]
    fn no_byte_string_makes_a_blob_reader_panic(bytes in arbitrary_bytes()) {
        let _ = blob_bytes_complete(&bytes);
        let _ = envelope_prefix(blob(), &bytes).is_ok();
        let _ = parse_filemap_l1(blob(), &bytes).is_ok();
        let _ = parse_filemap_l2(blob(), &bytes).is_ok();
        let _ = decode_single_or_legacy(blob(), &bytes, BlobKind::Single).is_ok();
        let _ = frame_slices(&bytes);
    }

    #[test]
    fn a_filemap_blob_is_whole_and_no_strict_prefix_of_it_is(language in "[a-z]{0,64}", with_l2 in any::<bool>()) {
        let l1 = sample_l1(language.clone());
        let l2 = sample_l2(language);
        let bytes = frame_filemap(&l1, with_l2.then_some(&l2)).expect("frame a filemap");

        prop_assert!(blob_bytes_complete(&bytes));
        prop_assert_eq!(parse_filemap_l1(blob(), &bytes).expect("decode L1"), l1);
        prop_assert_eq!(parse_filemap_l2(blob(), &bytes).expect("decode L2"), with_l2.then_some(l2));
        for cut in 0..bytes.len() {
            let torn = &bytes[..cut];
            prop_assert!(!blob_bytes_complete(torn), "a {cut}-byte prefix of {} bytes reads as whole", bytes.len());
            prop_assert!(parse_filemap_l1(blob(), torn).is_err(), "L1 decoded from a {cut}-byte prefix");
            prop_assert!(parse_filemap_l2(blob(), torn).is_err(), "L2 decoded from a {cut}-byte prefix");
        }
    }

    #[test]
    fn a_single_blob_is_whole_and_no_strict_prefix_of_it_is(words in prop::collection::vec("[a-z]{0,12}", 0..16)) {
        let bytes = encode_single_map(&words).expect("encode a single blob");

        prop_assert!(blob_bytes_complete(&bytes));
        let decoded = decode_single_or_legacy(blob(), &bytes, BlobKind::Single).expect("decode");
        prop_assert_eq!(rmp_serde::from_slice::<Vec<String>>(&decoded).expect("decode the map"), words);
        for cut in 0..bytes.len() {
            prop_assert!(
                !blob_bytes_complete(&bytes[..cut]),
                "a {cut}-byte prefix of {} bytes reads as whole",
                bytes.len()
            );
        }
    }

    #[test]
    fn a_single_blob_read_as_another_kind_is_refused(words in prop::collection::vec("[a-z]{0,12}", 0..4)) {
        let bytes = encode_single_map(&words).expect("encode a single blob");
        prop_assert!(decode_single_or_legacy(blob(), &bytes, BlobKind::FileMap).is_err());
        prop_assert!(parse_filemap_l1(blob(), &bytes).is_err());
    }
}

/// A header that claims a large uncompressed length over bytes that are no zstd frame is refused as
/// corrupt before any buffer of that length is reserved.
#[test]
fn a_header_length_without_a_frame_behind_it_is_refused_as_corrupt() {
    let payload = CompressedPayload {
        uncompressed_len: 400 * 1024 * 1024,
        bytes: b"not a zstd frame",
    };
    assert!(matches!(
        decompress_payload(blob(), payload),
        Err(StoreError::CorruptBlob { .. })
    ));
}

/// A frame states the length it decodes to; a header that disagrees is corrupt, whichever way.
#[test]
fn a_header_length_that_differs_from_the_frames_is_refused_as_corrupt() {
    let frame = compress_payload(&[7u8; 64]).expect("compress");
    for claimed in [0usize, 63, 65, 400 * 1024 * 1024] {
        let payload = CompressedPayload {
            uncompressed_len: claimed,
            bytes: &frame,
        };
        assert!(
            matches!(decompress_payload(blob(), payload), Err(StoreError::CorruptBlob { .. })),
            "a header claiming {claimed} bytes over a 64-byte frame is accepted"
        );
    }
    let whole = CompressedPayload {
        uncompressed_len: 64,
        bytes: &frame,
    };
    assert_eq!(decompress_payload(blob(), whole).expect("decode"), vec![7u8; 64]);
}

#[cfg(feature = "code-search")]
mod chunk {

    use super::*;

    fn chunk_blob(
        embedding_model: String,
        config_digest: String,
        embeddings: usize,
        extract_epoch: u16,
    ) -> crate::chunk::CodeChunkBlob {
        crate::chunk::CodeChunkBlob {
            schema_ver: SCHEMA_VER,
            embedding_dim: 4,
            embedding_model,
            chunks: Vec::new(),
            embeddings: vec![vec![0.5; 4]; embeddings],
            config_digest,
            extract_epoch,
        }
    }

    fn digest() -> impl Strategy<Value = String> {
        prop_oneof![Just(String::new()), "[0-9a-f]{16}"]
    }

    proptest! {
        #[test]
        fn a_chunk_header_states_what_was_written(
            model in "[a-z0-9-]{0,40}",
            config_digest in digest(),
            embeddings in 0usize..8,
            epoch in any::<u16>(),
        ) {
            let written = chunk_blob(model.clone(), config_digest.clone(), embeddings, epoch);
            let bytes = encode_chunk_blob(&written).expect("encode a chunk blob");

            prop_assert!(blob_bytes_complete(&bytes));
            prop_assert!(crate::store_blob_complete::chunk_prefix_complete(&bytes[..bytes.len().min(32)], bytes.len()));
            let header = chunk_header(blob(), &bytes, bytes.len()).expect("parse the header");
            prop_assert_eq!(header.peek.embedding_model, model);
            prop_assert_eq!(header.peek.config_digest, config_digest);
            prop_assert_eq!(header.peek.embedding_count, embeddings);
            prop_assert_eq!(header.peek.chunk_count, 0);
            prop_assert_eq!(header.peek.extract_epoch, epoch);
            let decoded = decode_chunk_or_legacy(blob(), &bytes).expect("decode the payload");
            let read: crate::chunk::CodeChunkBlob = rmp_serde::from_slice(&decoded).expect("decode the blob");
            prop_assert_eq!(read, written);
        }

        #[test]
        fn no_strict_prefix_of_a_digestless_chunk_blob_is_whole_or_decodes(
            model in "[a-z0-9-]{0,24}",
            embeddings in 0usize..4,
        ) {
            let bytes = encode_chunk_blob(&chunk_blob(model, String::new(), embeddings, 7)).expect("encode");
            for cut in 0..bytes.len() {
                let torn = &bytes[..cut];
                prop_assert!(!blob_bytes_complete(torn), "a {cut}-byte prefix of {} bytes reads as whole", bytes.len());
                prop_assert!(
                    !crate::store_blob_complete::chunk_prefix_complete(&torn[..torn.len().min(32)], cut),
                    "a {cut}-byte file with the head of a longer blob reads as whole"
                );
                prop_assert!(chunk_payload(blob(), torn).is_err(), "a payload read from a {cut}-byte prefix");
            }
        }

        #[test]
        fn no_byte_string_makes_a_chunk_reader_panic(bytes in arbitrary_bytes()) {
            let _ = chunk_header(blob(), &bytes, bytes.len()).is_ok();
            let _ = chunk_payload(blob(), &bytes).is_ok();
            let _ = decode_chunk_or_legacy(blob(), &bytes).is_ok();
            let _ = crate::store_blob_complete::chunk_prefix_complete(&bytes, bytes.len());
            let _ = rmp_serde::from_slice::<crate::chunk::CodeChunkBlobPeek>(&bytes).is_ok();
        }
    }

    /// A chunk blob that carries a config digest, cut short by exactly the digest's length, has the
    /// length of a legacy blob without one: every length check accepts it as whole.
    #[test]
    fn a_digest_bearing_chunk_blob_cut_by_the_digest_length_is_not_whole() {
        let bytes = encode_chunk_blob(&chunk_blob(
            "balanced".to_string(),
            "0123456789abcdef".to_string(),
            2,
            7,
        ))
        .expect("encode");
        let torn = &bytes[..bytes.len() - crate::config::rules::DIGEST_LEN];
        assert!(!blob_bytes_complete(torn), "a torn chunk blob reads as whole");
        assert!(
            chunk_payload(blob(), torn).is_err(),
            "a torn chunk blob yields a payload"
        );
        assert!(
            !crate::store_blob_complete::chunk_prefix_complete(&torn[..torn.len().min(512)], torn.len()),
            "the head of a torn chunk blob reads as whole"
        );
        assert!(
            chunk_header(blob(), &torn[..torn.len().min(512)], torn.len()).is_err(),
            "a torn chunk blob yields a header"
        );
    }

    /// A header that counts more items than its payload has bytes must not size the peek's item
    /// vectors off the count.
    #[test]
    fn a_header_counting_more_items_than_payload_bytes_is_corrupt() {
        let mut bytes = encode_chunk_blob(&chunk_blob("balanced".to_string(), String::new(), 2, 7)).expect("encode");
        assert!(chunk_header(blob(), &bytes, bytes.len()).is_ok());
        bytes[20..24].copy_from_slice(&5_000_000u32.to_le_bytes());
        assert!(chunk_header(blob(), &bytes, bytes.len()).is_err());
        bytes[20..24].copy_from_slice(&0u32.to_le_bytes());
        bytes[24..28].copy_from_slice(&5_000_000u32.to_le_bytes());
        assert!(chunk_header(blob(), &bytes, bytes.len()).is_err());
    }

    /// A length field near `u32::MAX` must not wrap the end offset into the file's own length, which
    /// a 32-bit `usize` would do.
    #[test]
    fn a_stated_length_near_the_u32_limit_is_never_whole() {
        let mut single = MAGIC.to_vec();
        single.extend_from_slice(&[1, 1]);
        single.extend_from_slice(&SCHEMA_VER.to_le_bytes());
        single.extend_from_slice(&0u32.to_le_bytes());
        single.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(!blob_bytes_complete(&single));

        let mut filemap = MAGIC.to_vec();
        filemap.extend_from_slice(&[1, 2]);
        filemap.extend_from_slice(&SCHEMA_VER.to_le_bytes());
        filemap.extend_from_slice(&0u32.to_le_bytes());
        filemap.extend_from_slice(&u32::MAX.to_le_bytes());
        filemap.extend_from_slice(&0u32.to_le_bytes());
        filemap.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(!blob_bytes_complete(&filemap));
    }
}
