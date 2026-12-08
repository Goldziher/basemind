//! Raw bytes as a code-chunk sidecar (`.chunk`): the header peek (`peek_chunk_state`), the full
//! decode and the texts-only decode. Invariant: every read returns a value or an `Err`, and the
//! peek allocates nothing from the counts its header states.

#![no_main]

use basemind_engine::store_blob_backend::BlobTier;
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use basemind_fuzz_engine::bench::{Bench, read_chunk};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    Bench::with(|bench| {
        bench.put(BlobTier::Chunk, data);
        read_chunk(bench.store());
    });
});
