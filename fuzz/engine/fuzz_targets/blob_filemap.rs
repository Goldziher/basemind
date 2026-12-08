//! Raw bytes as a combined file-map blob (`.fm`): L1 and L2 decode, the L2 presence probe and the
//! intact check an unclean-shutdown pass runs. Invariant: every read returns a value or an `Err`.

#![no_main]

use basemind_engine::store_blob_backend::BlobTier;
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use basemind_fuzz_engine::bench::{Bench, read_filemap};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    Bench::with(|bench| {
        bench.put(BlobTier::FileMap, data);
        read_filemap(bench.store());
    });
});
