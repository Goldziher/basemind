//! Properties of the persisted tombstone record: it survives its two encodings, a torn encoding is
//! refused, and no bytes make the decoder panic.

use proptest::prelude::*;

use super::*;

fn tombstone() -> impl Strategy<Value = DocTombstone> {
    ("(?s).{0,24}", "(?s).{0,24}", any::<u64>()).prop_map(|(hash_hex, guard_digest, timeout_secs)| DocTombstone {
        hash_hex,
        guard_digest,
        timeout_secs,
        refusal: None,
    })
}

proptest! {
    #[test]
    fn a_tombstone_survives_msgpack_and_json(tombstone in tombstone()) {
        let packed = rmp_serde::to_vec_named(&tombstone).expect("encode msgpack");
        prop_assert_eq!(&rmp_serde::from_slice::<DocTombstone>(&packed).expect("decode msgpack"), &tombstone);
        let json = serde_json::to_vec(&tombstone).expect("encode JSON");
        prop_assert_eq!(&serde_json::from_slice::<DocTombstone>(&json).expect("decode JSON"), &tombstone);
    }

    #[test]
    fn a_torn_tombstone_is_refused(tombstone in tombstone()) {
        let packed = rmp_serde::to_vec_named(&tombstone).expect("encode msgpack");
        for cut in 0..packed.len() {
            prop_assert!(rmp_serde::from_slice::<DocTombstone>(&packed[..cut]).is_err(), "msgpack cut at {cut}");
        }
        let json = serde_json::to_vec(&tombstone).expect("encode JSON");
        for cut in 0..json.len() {
            prop_assert!(serde_json::from_slice::<DocTombstone>(&json[..cut]).is_err(), "JSON cut at {cut}");
        }
    }

    #[test]
    fn no_byte_string_makes_the_tombstone_decoder_panic(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
        let _ = rmp_serde::from_slice::<DocTombstone>(&bytes).is_ok();
        let _ = serde_json::from_slice::<DocTombstone>(&bytes).is_ok();
    }
}
