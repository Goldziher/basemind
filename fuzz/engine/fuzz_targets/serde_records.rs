//! Persisted records decoded from msgpack and JSON: the file-map index, a file map's tiers, the
//! resolution facts, a chunk sidecar's payload and its header peek, the doc tombstone, the chunk
//! stamp, the workspace marker and the status sidecar. The first input byte picks the type and the
//! format. Invariants: decode never panics or over-allocates; a value that decoded from msgpack
//! encodes and decodes again to itself (types with `Eq` only: `f32` payloads compare unequal to
//! themselves when they hold a NaN).

#![no_main]

use std::fmt::Debug;

use basemind_engine::chunk::{CodeChunkBlob, CodeChunkBlobPeek, CodeChunkTexts};
use basemind_engine::chunk_stamp::ChunkStamp;
use basemind_engine::extract::{FileMapL1, FileMapL2};
use basemind_engine::intel::model::FileResolvedRefs;
use basemind_engine::store::{Index, StatusSidecar, WorkspaceMarker};
use basemind_engine::store_doc_tombstone::DocTombstone;
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use libfuzzer_sys::fuzz_target;
use serde::Serialize;
use serde::de::DeserializeOwned;

fn decode<T: DeserializeOwned>(data: &[u8], json: bool) {
    if json {
        let _ = serde_json::from_slice::<T>(data);
    } else {
        let _ = rmp_serde::from_slice::<T>(data);
    }
}

fn round_trip<T: DeserializeOwned + Serialize + PartialEq + Debug>(data: &[u8], json: bool) {
    decode::<T>(data, json);
    if json {
        return;
    }
    if let Ok(value) = rmp_serde::from_slice::<T>(data) {
        let encoded = rmp_serde::to_vec_named(&value).expect("a decoded value encodes");
        let back: T = rmp_serde::from_slice(&encoded).expect("an encoded value decodes");
        assert_eq!(value, back, "a value changed across an encode and decode");
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Some((&selector, body)) = data.split_first() else {
        return;
    };
    let json = (selector / 16) % 2 == 1;
    match selector % 12 {
        0 => decode::<Index>(body, json),
        1 => round_trip::<FileMapL1>(body, json),
        2 => round_trip::<FileMapL2>(body, json),
        3 => round_trip::<FileResolvedRefs>(body, json),
        4 => decode::<CodeChunkBlob>(body, json),
        5 => decode::<CodeChunkTexts>(body, json),
        6 => decode::<CodeChunkBlobPeek>(body, json),
        7 => round_trip::<DocTombstone>(body, json),
        8 => round_trip::<ChunkStamp>(body, json),
        9 => decode::<WorkspaceMarker>(body, json),
        10 => decode::<StatusSidecar>(body, json),
        _ => decode::<Index>(body, json),
    }
});
