//! Dropping a file's cached resolution facts, so the pass after a component install recomputes them.
//!
//! Split out of `store_blob.rs`, which is at the module-size cap. [`Store::forget_resolved`] is the
//! one caller-facing piece: the resolve cache is keyed by content hash and
//! [`crate::intel::model::RESOLVE_EPOCH`], neither of which moves when a component starts answering,
//! so an installed component's facts and a fallback's are indistinguishable to it.

use crate::hashing;
use crate::store::Store;
use crate::store_blob_backend::BlobTier;

impl Store {
    /// Drop a file's cached resolution facts, so the next resolve pass recomputes them.
    ///
    /// A component installed after a scan fell back changes which engine answers without changing
    /// the content hash or [`crate::intel::model::RESOLVE_EPOCH`], so
    /// [`crate::intel::resolve_cache`] cannot tell the fallback's facts from the component's. The
    /// refresh that follows an install forgets them instead
    /// ([`crate::scanner_incremental::scan_paths_forcing_resolve_with_sink`]). The blob is
    /// content-addressed, so every path holding the same bytes is recomputed once. A blob that is
    /// already gone (or unremovable) is not an error: the next pass misses either way.
    pub fn forget_resolved(&self, hash_hex: &str) {
        let Some(hash) = hashing::from_hex(hash_hex) else {
            return;
        };
        match (*self.blobs).delete(BlobTier::Rref, &hash) {
            Ok(()) => self.blob_presence.invalidate(),
            Err(error) => tracing::debug!(%error, hash = hash_hex, "forget_resolved: could not drop the cached facts"),
        }
    }
}
