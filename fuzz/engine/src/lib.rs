//! Shared harness code of the `basemind-engine` fuzz targets.
//!
//! `bench` holds one long-lived store over an in-memory blob store, so a target feeds bytes to the
//! engine's blob decoders without paying a store open per input. `envelope` and `archive` build
//! structured inputs (a blob envelope with a header the fuzzer can steer, a tar archive with a
//! manifest) so mutation reaches past the first magic and digest checks.

pub mod archive;
pub mod bench;
pub mod envelope;

/// Inputs above this size are skipped: no decoder needs more to show a bug, and a larger input only
/// slows the run.
pub const MAX_INPUT_BYTES: usize = 1 << 20;
