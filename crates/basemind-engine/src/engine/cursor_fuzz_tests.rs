//! Properties of the cursor codec: what is encoded decodes to the same value, and no string a client
//! sends back makes a decoder panic or allocate beyond its length.

use proptest::prelude::*;

use super::*;

fn segment() -> impl Strategy<Value = Segment> {
    (
        "(?s).{0,24}",
        "(?s).{0,24}",
        proptest::option::of("[a-z_]{0,12}"),
        any::<u64>(),
        proptest::option::of(("(?s).{0,24}", proptest::option::of("[a-z:]{0,12}"), any::<u64>())),
        proptest::option::of("[0-9a-f]{0,40}"),
    )
        .prop_map(|(path, name, kind, occurrence, signature, anchor)| Segment {
            path: crate::path::RelPath::from(path),
            name,
            kind,
            occurrence,
            signature,
            anchor,
        })
}

proptest! {
    #[test]
    fn base64url_round_trips_any_bytes(bytes in prop::collection::vec(any::<u8>(), 0..300)) {
        let encoded = base64url_encode(&bytes);
        prop_assert!(encoded.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        prop_assert_eq!(base64url_decode(&encoded), Ok(bytes));
    }

    #[test]
    fn base64url_decoding_any_string_stays_within_its_length(text in "(?s).{0,300}") {
        if let Ok(decoded) = base64url_decode(&text) {
            prop_assert!(decoded.len() <= text.len() * 3 / 4 + 1);
        }
    }

    #[test]
    fn a_fjall_cursor_round_trips_any_key(key in prop::collection::vec(any::<u8>(), 0..200)) {
        let cursor = Cursor::encode_fjall(&key);
        prop_assert_eq!(cursor.decode_fjall().expect("decode"), key);
    }

    #[test]
    fn an_in_memory_cursor_round_trips_any_position(offset in any::<u64>(), snapshot in any::<u32>()) {
        let cursor = Cursor::encode_in_memory(offset, snapshot);
        prop_assert_eq!(cursor.decode_in_memory().expect("decode"), (offset, snapshot));
    }

    #[test]
    fn a_cursor_carrying_a_segment_round_trips(offset in any::<u64>(), snapshot in any::<u32>(), segment in segment()) {
        let cursor = Cursor::encode_in_memory_at(offset, snapshot, Some(segment.clone()));
        prop_assert_eq!(cursor.decode_in_memory_at().expect("decode"), (offset, snapshot, Some(segment)));
    }

    #[test]
    fn decoding_any_string_returns_a_value_or_an_error(text in "(?s).{0,300}") {
        let cursor = Cursor(text);
        let _ = cursor.decode_fjall();
        let _ = cursor.decode_in_memory();
        let _ = cursor.decode_in_memory_at();
    }

    #[test]
    fn decoding_any_base64url_text_returns_a_value_or_an_error(text in "[A-Za-z0-9_=-]{0,300}") {
        let cursor = Cursor(text);
        let _ = cursor.decode_fjall();
        let _ = cursor.decode_in_memory_at();
    }

    #[test]
    fn decoding_a_cut_cursor_returns_a_value_or_an_error(offset in any::<u64>(), snapshot in any::<u32>(), segment in segment()) {
        let full = Cursor::encode_in_memory_at(offset, snapshot, Some(segment)).0;
        for cut in 0..full.len() {
            let _ = Cursor(full[..cut].to_string()).decode_in_memory_at();
        }
    }
}
