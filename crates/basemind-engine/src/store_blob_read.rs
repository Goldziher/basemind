//! Reading a blob through a [`BlobStore`]: the located bytes of one tier and the file-map readers
//! over them, with and without a [`crate::store::Store`].

use std::path::{Path, PathBuf};

use crate::extract::{FileMapL1, FileMapL2};
use crate::hashing;
use crate::store::{StoreError, check_schema};
use crate::store_blob::{parse_filemap_l1, parse_filemap_l2};
use crate::store_blob_backend::{BlobStore, BlobTier, FsBlobStore};
use crate::store_blob_layout::blob_path;

/// Read the blob of `tier` named by `hash_hex` from `blobs`, returning the path of its place in the
/// namespace directory `namespace`, which labels errors about its bytes. A hash that is not 64 hex digits
/// names no blob.
pub(crate) fn read_blob_located(
    blobs: &dyn BlobStore,
    namespace: &Path,
    hash_hex: &str,
    tier: BlobTier,
) -> Result<Option<(PathBuf, Vec<u8>)>, StoreError> {
    let Some(hash) = hashing::from_hex(hash_hex) else {
        return Ok(None);
    };
    Ok(blobs
        .get(tier, &hash)?
        .map(|bytes| (blob_path(namespace, hash_hex, tier.suffix()), bytes)))
}

/// Read one file's L1 outline straight out of the global blob directory.
///
/// Blobs are content-addressed, so `namespace` + the hash is the whole identity of the read — no
/// index, no view, and no [`crate::store::Store`] (hence no store lock). That is what lets the MCP read stack's
/// L1 cache (`crate::engine::l1_cache`) serve a miss from a `&self` method on a shared, lock-free
/// handle instead of having to reach back through the async `RwLock<Store>` every reader holds.
pub fn read_l1_blob_in(namespace: &Path, hash_hex: &str) -> Result<Option<FileMapL1>, StoreError> {
    read_l1_blob_from(&FsBlobStore::new(namespace), namespace, hash_hex)
}

/// [`read_l1_blob_in`] over any blob store; `namespace` only labels errors.
pub(crate) fn read_l1_blob_from(
    blobs: &dyn BlobStore,
    namespace: &Path,
    hash_hex: &str,
) -> Result<Option<FileMapL1>, StoreError> {
    let Some((path, bytes)) = read_blob_located(blobs, namespace, hash_hex, BlobTier::FileMap)? else {
        return Ok(None);
    };
    let map = parse_filemap_l1(&path, &bytes)?;
    check_schema(map.schema_ver)?;
    Ok(Some(map))
}

/// Read one file's L2 calls straight out of the global blob directory — the [`crate::store::Store`]-free twin of
/// [`read_l1_blob_in`]. `Ok(None)` when the blob is absent or carries no L2 tier.
pub fn read_l2_blob_in(namespace: &Path, hash_hex: &str) -> Result<Option<FileMapL2>, StoreError> {
    read_l2_blob_from(&FsBlobStore::new(namespace), namespace, hash_hex)
}

/// [`read_l2_blob_in`] over any blob store; `namespace` only labels errors.
pub(crate) fn read_l2_blob_from(
    blobs: &dyn BlobStore,
    namespace: &Path,
    hash_hex: &str,
) -> Result<Option<FileMapL2>, StoreError> {
    let Some((path, bytes)) = read_blob_located(blobs, namespace, hash_hex, BlobTier::FileMap)? else {
        return Ok(None);
    };
    match parse_filemap_l2(&path, &bytes)? {
        Some(map) => {
            check_schema(map.schema_ver)?;
            Ok(Some(map))
        }
        None => Ok(None),
    }
}
