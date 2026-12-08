//! The manifest an index archive opens with, from raw JSON: the typed decode, the format-stamp
//! check and the blob-name test. Invariants: no panic; a manifest that decoded encodes and decodes
//! to itself; a name `is_blob_name` accepts is 64 lowercase hex digits and a known tier suffix.

#![no_main]

use basemind_engine::index_archive::{Manifest, check_compatible, is_blob_name};
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    if let Ok(manifest) = serde_json::from_slice::<Manifest>(data) {
        let _ = check_compatible(&manifest);
        let encoded = serde_json::to_vec(&manifest).expect("a manifest encodes");
        let back: Manifest = serde_json::from_slice(&encoded).expect("an encoded manifest decodes");
        assert_eq!(manifest, back, "a manifest changed across JSON");
        for blob in &manifest.blobs {
            if is_blob_name(&blob.name) {
                let stem_len = blob.name.find('.').unwrap_or(blob.name.len());
                assert_eq!(
                    stem_len, 64,
                    "blob name {:?} is not 64 characters before its tier",
                    blob.name
                );
                assert!(
                    blob.name[..stem_len]
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "blob name {:?} is not lowercase hex",
                    blob.name
                );
            }
        }
    } else if let Ok(text) = std::str::from_utf8(data) {
        let _ = is_blob_name(text);
    }
});
