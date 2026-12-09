//! Properties of the chunk stamp kept in a file's index row: it survives its encodings, a torn
//! encoding is refused, and its two questions agree with the values it was taken from.

use proptest::prelude::*;

use super::*;

fn stamp() -> impl Strategy<Value = ChunkStamp> {
    (any::<u64>(), any::<u16>(), any::<u64>(), any::<bool>(), any::<bool>()).prop_map(
        |(config, extract_epoch, model, no_chunks, embedded)| ChunkStamp {
            config,
            extract_epoch,
            model,
            no_chunks,
            embedded,
        },
    )
}

proptest! {
    #[test]
    fn a_stamp_survives_msgpack_and_json(stamp in stamp()) {
        let packed = rmp_serde::to_vec_named(&stamp).expect("encode msgpack");
        prop_assert_eq!(rmp_serde::from_slice::<ChunkStamp>(&packed).expect("decode msgpack"), stamp);
        let json = serde_json::to_vec(&stamp).expect("encode JSON");
        prop_assert_eq!(serde_json::from_slice::<ChunkStamp>(&json).expect("decode JSON"), stamp);
    }

    #[test]
    fn a_torn_stamp_is_refused(stamp in stamp()) {
        let packed = rmp_serde::to_vec_named(&stamp).expect("encode msgpack");
        for cut in 0..packed.len() {
            prop_assert!(rmp_serde::from_slice::<ChunkStamp>(&packed[..cut]).is_err(), "msgpack cut at {cut}");
        }
    }

    #[test]
    fn no_byte_string_makes_the_stamp_decoder_panic(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let _ = rmp_serde::from_slice::<ChunkStamp>(&bytes).is_ok();
        let _ = serde_json::from_slice::<ChunkStamp>(&bytes).is_ok();
    }

    #[test]
    fn a_stamp_is_current_only_for_its_digest_and_epochs_up_to_its_own(
        digest in "[a-z0-9]{0,16}",
        other in "[a-z0-9]{0,16}",
        epoch in any::<u16>(),
        newer in 1u16..=100,
    ) {
        let stamp = ChunkStamp {
            config: short_hash(&digest),
            extract_epoch: epoch,
            model: 0,
            no_chunks: false,
            embedded: false,
        };
        prop_assert!(stamp.current(&digest, epoch));
        prop_assert!(stamp.current(&digest, 0));
        if let Some(later) = epoch.checked_add(newer) {
            prop_assert!(!stamp.current(&digest, later), "epoch {epoch} is current for {later}");
        }
        if other != digest {
            prop_assert!(!stamp.current(&other, epoch), "{other:?} is current under {digest:?}");
        }
    }

    #[test]
    fn a_stamp_embeds_with_its_model_or_when_no_chunk_needs_one(
        model in "[a-z]{1,12}",
        other in "[a-z]{1,12}",
        no_chunks in any::<bool>(),
        embedded in any::<bool>(),
    ) {
        let stamp = ChunkStamp {
            config: 0,
            extract_epoch: 0,
            model: short_hash(&model),
            no_chunks,
            embedded,
        };
        prop_assert_eq!(stamp.embeds_with(&model), no_chunks || embedded);
        if other != model {
            prop_assert_eq!(stamp.embeds_with(&other), no_chunks);
        }
    }
}
