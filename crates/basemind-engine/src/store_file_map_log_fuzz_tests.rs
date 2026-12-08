//! Properties of the delta log's framing: a torn or damaged log replays a prefix of what was written,
//! never a frame that was not.

use proptest::prelude::*;

use super::*;

fn payloads() -> impl Strategy<Value = Vec<Vec<u8>>> {
    prop::collection::vec(prop::collection::vec(any::<u8>(), 0..48), 0..6)
}

fn logged(payloads: &[Vec<u8>]) -> Vec<u8> {
    let mut log = Vec::new();
    for payload in payloads {
        push_frame(&mut log, payload).expect("push a frame");
    }
    log
}

fn replayed(log: &[u8]) -> Vec<Vec<u8>> {
    frames(log).map(<[u8]>::to_vec).collect()
}

proptest! {
    #[test]
    fn every_frame_written_is_replayed_in_order(payloads in payloads()) {
        prop_assert_eq!(replayed(&logged(&payloads)), payloads);
    }

    #[test]
    fn a_log_cut_anywhere_replays_a_prefix_of_what_was_written(payloads in payloads()) {
        let log = logged(&payloads);
        for cut in 0..=log.len() {
            let seen = replayed(&log[..cut]);
            prop_assert!(seen.len() <= payloads.len());
            prop_assert_eq!(&seen[..], &payloads[..seen.len()], "a {}-byte cut replayed a frame that was not written", cut);
            if cut < log.len() {
                prop_assert!(seen.len() < payloads.len() || payloads.is_empty(), "a {cut}-byte cut replayed every frame");
            }
        }
    }

    #[test]
    fn a_damaged_byte_ends_the_replay_at_its_frame(
        payloads in payloads().prop_filter("a log with a byte to damage", |p| !p.is_empty()),
        at in any::<prop::sample::Index>(),
        flip in 1u8..=255,
    ) {
        let mut log = logged(&payloads);
        let at = at.index(log.len());
        log[at] ^= flip;
        let seen = replayed(&log);
        prop_assert_eq!(&seen[..], &payloads[..seen.len().min(payloads.len())]);
        let mut frame_start = 0;
        for (index, payload) in payloads.iter().enumerate() {
            let frame_end = frame_start + FRAME_HEADER_LEN + payload.len();
            if at < frame_end {
                prop_assert!(seen.len() <= index, "damage at byte {at} left frame {index} replayed");
                break;
            }
            frame_start = frame_end;
        }
    }

    #[test]
    fn no_byte_string_makes_the_log_reader_panic(bytes in prop::collection::vec(any::<u8>(), 0..300)) {
        let _ = frames(&bytes).count();
        let _ = rmp_serde::from_slice::<BaseStamp>(&bytes).is_ok();
        let _ = rmp_serde::from_slice::<DeltaIn>(&bytes).is_ok();
    }
}
