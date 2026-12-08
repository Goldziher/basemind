//! Raw bytes as a single-frame blob: a document (`.doc`) and a resolution record (`.rref`).
//! Invariant: every read returns a value or an `Err`.

#![no_main]

use basemind_engine::store_blob_backend::BlobTier;
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use basemind_fuzz_engine::bench::{Bench, read_single};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    Bench::with(|bench| {
        bench.put(BlobTier::Doc, data);
        bench.put(BlobTier::Rref, data);
        read_single(bench.store());
    });
});
