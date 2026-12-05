//! The content-addressed blob cache behind a trait: [`BlobStore`], its filesystem implementation
//! [`FsBlobStore`] (today's `<hash>.<tier>.msgpack` layout, flat or sharded) and, behind
//! `test-support`, an in-memory one.
//!
//! A blob is keyed by its tier and content hash alone. The implementation is called once per file,
//! never per row, so a trait object costs nothing measurable.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use crate::hashing::{Hash, from_hex, hex};
use crate::store::StoreError;
use crate::store_blob::{read_if_exists, write_bytes_atomic};
use crate::store_blob_layout::{blob_files, blob_path, displaced_blob_path, locate_blob, with_located};

/// The file-suffix tier of a blob: which record the content hash names. (`BlobKind` names the
/// envelope kind inside the file.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum BlobTier {
    /// The combined file map (`.fm`).
    FileMap,
    /// A document record (`.doc`).
    Doc,
    /// A file's resolution record (`.rref`).
    Rref,
    /// A file's code-chunk sidecar (`.chunk`).
    Chunk,
}

impl BlobTier {
    /// Every tier, in suffix order.
    pub const ALL: [Self; 4] = [Self::FileMap, Self::Doc, Self::Rref, Self::Chunk];

    /// The file-name suffix of the tier, dot included.
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::FileMap => ".fm.msgpack",
            Self::Doc => ".doc.msgpack",
            Self::Rref => ".rref.msgpack",
            Self::Chunk => ".chunk.msgpack",
        }
    }

    /// The tier and the hash a blob file name `<hash>.<tier>.msgpack` names, or `None` for any
    /// other name (a temporary file, a tier this binary does not know).
    pub fn parse_file_name(name: &str) -> Option<(Self, Hash)> {
        Self::ALL.into_iter().find_map(|tier| {
            let stem = name.strip_suffix(tier.suffix())?;
            Some((tier, from_hex(stem)?))
        })
    }
}

/// One stored blob, as [`BlobStore::list`] reports it: what GC and `cache stats` need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobEntry {
    /// The tier of the blob.
    pub tier: BlobTier,
    /// Content hash the blob is stored under.
    pub hash: Hash,
    /// Stored size in bytes.
    pub size: u64,
    /// When the blob was last written or touched.
    pub touched: SystemTime,
}

/// A [`BlobStore`] shared between a [`crate::store::Store`], its detached handles and caches.
pub type SharedBlobStore = Arc<dyn BlobStore>;

/// A store of content-addressed blobs.
pub trait BlobStore: Send + Sync + std::fmt::Debug {
    /// The bytes stored under `hash` in `tier`, or `None` when there are none.
    fn get(&self, tier: BlobTier, hash: &Hash) -> Result<Option<Vec<u8>>, StoreError>;

    /// Store `bytes` under `hash` in `tier`. Idempotent; replaces differing bytes whole. A `get`
    /// sees the old bytes or the new, never a prefix.
    fn put(&self, tier: BlobTier, hash: &Hash, bytes: &[u8]) -> Result<(), StoreError>;

    /// Whether a blob is stored under `hash` in `tier`.
    fn contains(&self, tier: BlobTier, hash: &Hash) -> Result<bool, StoreError>;

    /// Remove the blob under `hash` in `tier`; removing an absent one succeeds.
    fn delete(&self, tier: BlobTier, hash: &Hash) -> Result<(), StoreError>;

    /// Refresh the last-written time of the blob under `hash` in `tier` to now, so a sweep that keeps
    /// recent blobs keeps it. Fails when the blob is absent.
    fn touch(&self, tier: BlobTier, hash: &Hash) -> Result<(), StoreError>;

    /// Every blob of `tier`. An error item ends the listing: a sweep never decides on a partial one.
    fn list(&self, tier: BlobTier) -> Box<dyn Iterator<Item = Result<BlobEntry, StoreError>> + '_>;
}

/// The filesystem [`BlobStore`]: one blob namespace directory, in the layout of this binary.
#[derive(Debug, Clone)]
pub struct FsBlobStore {
    dir: PathBuf,
}

impl FsBlobStore {
    /// The store over the blob namespace directory `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The blob namespace directory.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

fn io_error(path: PathBuf, source: std::io::Error) -> StoreError {
    StoreError::Io { path, source }
}

impl BlobStore for FsBlobStore {
    fn get(&self, tier: BlobTier, hash: &Hash) -> Result<Option<Vec<u8>>, StoreError> {
        let hash_hex = hex(hash);
        let placed = blob_path(&self.dir, &hash_hex, tier.suffix());
        if let Some(bytes) = read_if_exists(&placed)? {
            return Ok(Some(bytes));
        }
        read_if_exists(&locate_blob(&self.dir, &hash_hex, tier.suffix()))
    }

    fn put(&self, tier: BlobTier, hash: &Hash, bytes: &[u8]) -> Result<(), StoreError> {
        let path = blob_path(&self.dir, &hex(hash), tier.suffix());
        if std::fs::read(&path).is_ok_and(|existing| existing == bytes) {
            return Ok(());
        }
        write_bytes_atomic(path, bytes)
    }

    fn contains(&self, tier: BlobTier, hash: &Hash) -> Result<bool, StoreError> {
        let path = locate_blob(&self.dir, &hex(hash), tier.suffix());
        match std::fs::metadata(&path) {
            Ok(meta) => Ok(meta.is_file()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(io_error(path, source)),
        }
    }

    fn delete(&self, tier: BlobTier, hash: &Hash) -> Result<(), StoreError> {
        let hash_hex = hex(hash);
        // Both layouts: a copy left in the other one would be moved back into place by the next read.
        for path in [
            blob_path(&self.dir, &hash_hex, tier.suffix()),
            displaced_blob_path(&self.dir, &hash_hex, tier.suffix()),
        ] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(io_error(path, source)),
            }
        }
        Ok(())
    }

    fn touch(&self, tier: BlobTier, hash: &Hash) -> Result<(), StoreError> {
        let hash_hex = hex(hash);
        with_located(&self.dir, &hash_hex, tier.suffix(), |path| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(SystemTime::now()))
        })
        .map_err(|source| io_error(blob_path(&self.dir, &hash_hex, tier.suffix()), source))
    }

    fn list(&self, tier: BlobTier) -> Box<dyn Iterator<Item = Result<BlobEntry, StoreError>> + '_> {
        let files = match blob_files(&self.dir) {
            Ok(files) => files,
            Err(source) => return Box::new(std::iter::once(Err(io_error(self.dir.clone(), source)))),
        };
        Box::new(
            files
                .into_iter()
                .scan(false, move |ended, path| {
                    if *ended {
                        return None;
                    }
                    let item = list_entry(tier, path);
                    *ended = matches!(item, Some(Err(_)));
                    Some(item)
                })
                .flatten(),
        )
    }
}

/// The entry for the blob file `path` when it is a blob of `tier`; `None` for any other file or one
/// deleted since the directory was read.
fn list_entry(tier: BlobTier, path: PathBuf) -> Option<Result<BlobEntry, StoreError>> {
    let (found, hash) = BlobTier::parse_file_name(path.file_name()?.to_str()?)?;
    if found != tier {
        return None;
    }
    match std::fs::metadata(&path) {
        Ok(meta) => Some(Ok(BlobEntry {
            tier,
            hash,
            size: meta.len(),
            touched: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        })),
        // Gone since the directory was read: a concurrent delete, not damage.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => Some(Err(io_error(path, source))),
    }
}

/// A [`BlobStore`] held in memory, for tests of the callers of a store.
#[cfg(feature = "test-support")]
#[derive(Debug, Default)]
pub struct MemoryBlobStore {
    blobs: std::sync::Mutex<MemoryBlobs>,
}

#[cfg(feature = "test-support")]
type MemoryBlobs = std::collections::BTreeMap<(BlobTier, Hash), (Vec<u8>, SystemTime)>;

#[cfg(feature = "test-support")]
impl MemoryBlobStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn blobs(&self) -> std::sync::MutexGuard<'_, MemoryBlobs> {
        self.blobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(feature = "test-support")]
impl BlobStore for MemoryBlobStore {
    fn get(&self, tier: BlobTier, hash: &Hash) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.blobs().get(&(tier, *hash)).map(|(bytes, _)| bytes.clone()))
    }

    fn put(&self, tier: BlobTier, hash: &Hash, bytes: &[u8]) -> Result<(), StoreError> {
        self.blobs().insert((tier, *hash), (bytes.to_vec(), SystemTime::now()));
        Ok(())
    }

    fn contains(&self, tier: BlobTier, hash: &Hash) -> Result<bool, StoreError> {
        Ok(self.blobs().contains_key(&(tier, *hash)))
    }

    fn delete(&self, tier: BlobTier, hash: &Hash) -> Result<(), StoreError> {
        self.blobs().remove(&(tier, *hash));
        Ok(())
    }

    fn touch(&self, tier: BlobTier, hash: &Hash) -> Result<(), StoreError> {
        match self.blobs().get_mut(&(tier, *hash)) {
            Some((_, touched)) => {
                *touched = SystemTime::now();
                Ok(())
            }
            None => Err(io_error(
                PathBuf::from(format!("{}{}", hex(hash), tier.suffix())),
                std::io::Error::from(std::io::ErrorKind::NotFound),
            )),
        }
    }

    fn list(&self, tier: BlobTier) -> Box<dyn Iterator<Item = Result<BlobEntry, StoreError>> + '_> {
        let entries: Vec<_> = self
            .blobs()
            .iter()
            .filter(|((found, _), _)| *found == tier)
            .map(|((_, hash), (bytes, touched))| {
                Ok(BlobEntry {
                    tier,
                    hash: *hash,
                    size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                    touched: *touched,
                })
            })
            .collect();
        Box::new(entries.into_iter())
    }
}

#[cfg(test)]
#[path = "store_blob_backend_tests.rs"]
mod tests;
