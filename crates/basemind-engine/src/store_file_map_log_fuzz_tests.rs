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

/// A log whose first frame stamps a base file and whose second is a delta of `index`.
fn log_with_delta(view_dir: &Path, index: &Index) -> BaseStamp {
    std::fs::write(view_dir.join(INDEX_FILE), b"base").expect("write a base file");
    let stamp = BaseStamp::of_path(&view_dir.join(INDEX_FILE)).expect("stamp the base");
    let state = FileMapState::new();
    let mut log = Vec::new();
    push_frame(&mut log, &rmp_serde::to_vec_named(&stamp).expect("encode the stamp")).expect("push the stamp");
    push_frame(&mut log, &state.encode_delta(index).expect("encode a delta")).expect("push the delta");
    std::fs::write(view_dir.join(LOG_FILE), log).expect("write the log");
    stamp
}

#[test]
fn a_delta_frame_of_the_current_versions_applies() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut delta = Index::empty();
    delta.generation = 9;
    let stamp = log_with_delta(dir.path(), &delta);
    let mut index = Index::empty();
    apply_log(dir.path(), stamp, &mut index).expect("apply a current delta");
    assert_eq!(index.generation, 9);
}

#[test]
fn a_delta_frame_of_another_version_is_refused_and_leaves_the_map_unstamped() {
    let mut newer_schema = Index::empty();
    newer_schema.schema_ver += 1;
    let mut newer_layout = Index::empty();
    newer_layout.blob_layout += 1;
    for (delta, refused) in [(newer_schema, "schema"), (newer_layout, "layout")] {
        let dir = tempfile::tempdir().expect("tempdir");
        let stamp = log_with_delta(dir.path(), &delta);
        let mut index = Index::empty();
        let before = index.clone();
        let result = apply_log(dir.path(), stamp, &mut index);
        assert!(
            matches!(result, Err(StoreError::NewerSchema { .. })),
            "a newer {refused} was applied"
        );
        assert_eq!(index, before, "a newer {refused} stamped the map");
    }
}
