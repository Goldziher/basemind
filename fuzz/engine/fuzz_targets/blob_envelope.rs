//! A steerable `BMB1` envelope (see `EnvelopeInput`) stored under every tier and read back through
//! every reader. Reaches the zstd frames, the msgpack decode behind them and the torn-blob checks
//! that raw bytes seldom get to. A cut envelope is a writer that died mid-`put`: no reader may
//! panic on it, and the intact checks must refuse it.

#![no_main]

use basemind_engine::store_blob_backend::BlobTier;
use basemind_fuzz_engine::bench::{Bench, read_chunk, read_filemap, read_single};
use basemind_fuzz_engine::envelope::EnvelopeInput;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: EnvelopeInput| {
    let bytes = input.build();
    Bench::with(|bench| {
        for tier in BlobTier::ALL {
            bench.put(tier, &bytes);
        }
        read_filemap(bench.store());
        read_chunk(bench.store());
        read_single(bench.store());
    });
});
