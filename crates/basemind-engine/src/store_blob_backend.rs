//! The content-addressed blob cache behind a trait: [`BlobStore`], its filesystem implementation
//! [`FsBlobStore`] (today's `<hash>.<tier>.msgpack` layout, flat or sharded) and, behind
//! `test-support`, an in-memory one.
//!
//! A blob is keyed by its tier and content hash alone. The implementation is called once per file,
//! never per row, so a trait object costs nothing measurable.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::hashing::{Hash, from_hex, hex};
use crate::store::StoreError;
use crate::store_blob::{blob_bytes_complete, read_if_exists, write_blob_bytes};
use crate::store_blob_layout::{
    blob_files, blob_path, displaced_blob_path, locate_after_miss, locate_blob, with_located,
};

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
    /// other name (a temporary file, a tier this binary does not know, a hash in uppercase: the
    /// store writes lowercase, so an uppercase name is not at the path its hash maps to).
    pub fn parse_file_name(name: &str) -> Option<(Self, Hash)> {
        Self::ALL.into_iter().find_map(|tier| {
            let stem = name.strip_suffix(tier.suffix())?;
            if stem.bytes().any(|byte| byte.is_ascii_uppercase()) {
                return None;
            }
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

/// What a [`BlobStore::items`] listing can hold: a blob a current tier names, or a file a sweep must
/// still see but no tier owns.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BlobItem {
    /// A blob this release reads and writes.
    Blob(BlobEntry),
    /// A file in the store that names no blob of a current tier.
    Stray(BlobStray),
}

/// A file a blob store holds that no current tier names: a temporary file a writer staged, a blob
/// of a format an earlier release dropped, a twin in the layout this release does not read, or an
/// unrecognised file. A sweep reports it so the counts cover everything the store occupies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobStray {
    /// The file's name within the store's namespace.
    pub name: String,
    /// Stored size in bytes.
    pub size: u64,
    /// When the file was last written.
    pub touched: SystemTime,
    /// What the file is.
    pub kind: BlobStrayKind,
}

/// The kinds of stray [`BlobStore::items`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum BlobStrayKind {
    /// A temporary file a writer staged; reaped once it is older than the grace window.
    Temp,
    /// A blob of a format an earlier release dropped; reaped on sight.
    Legacy,
    /// A copy outside this release's layout of a blob that is in place; reaped on sight.
    DisplacedTwin,
    /// A file that names no blob; counted but never reaped.
    Unknown,
}

/// A [`BlobStore`] shared between a [`crate::store::Store`], its detached handles and caches.
pub type SharedBlobStore = Arc<dyn BlobStore>;

/// A store of content-addressed blobs.
pub trait BlobStore: Send + Sync + std::fmt::Debug {
    /// The bytes stored under `hash` in `tier`, or `None` when there are none. A store never
    /// returns the prefix of a blob an interrupted `put` left behind.
    fn get(&self, tier: BlobTier, hash: &Hash) -> Result<Option<Vec<u8>>, StoreError>;

    /// Up to `max` leading bytes of the blob under `hash` in `tier`, with the blob's full length, or
    /// `None` when it is absent. The default reads the whole blob and truncates; a store that can
    /// read a prefix overrides it, so a header peek does not decode a payload it will not use.
    fn read_prefix(&self, tier: BlobTier, hash: &Hash, max: usize) -> Result<Option<(Vec<u8>, usize)>, StoreError> {
        Ok(self.get(tier, hash)?.map(|mut bytes| {
            let total = bytes.len();
            bytes.truncate(max.min(total));
            (bytes, total)
        }))
    }

    /// Store `bytes` under `hash` in `tier`. Idempotent; replaces differing bytes whole. A `get`
    /// sees the old bytes or the new, never a prefix.
    ///
    /// `get` returns `Vec<u8>` rather than `Bytes`: every caller parses or decompresses the bytes
    /// immediately, the filesystem store's `read` already produces a `Vec`, and the in-memory store
    /// copies to hand them out. A cheaply shared buffer would add an allocation type to every
    /// reader for no copy it saves on this path.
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

    /// Every file the store holds, in one pass: the blobs of every tier and the strays a sweep must
    /// report. A store that can walk its namespace itself overrides this; the default chains
    /// [`BlobStore::list`] over [`BlobTier::ALL`] and reports no strays. An error item ends the
    /// listing: a sweep never decides on a partial one.
    fn items(&self) -> Box<dyn Iterator<Item = Result<BlobItem, StoreError>> + '_> {
        Box::new(BlobTier::ALL.into_iter().flat_map(move |tier| {
            self.list(tier)
                .map(move |entry| entry.map(|blob| BlobItem::Blob(BlobEntry { tier, ..blob })))
        }))
    }

    /// Remove a stray [`BlobStore::items`] reported. Removing an absent one succeeds. A store that
    /// reports no strays never needs it.
    fn delete_stray(&self, _stray: &BlobStray) -> Result<(), StoreError> {
        Ok(())
    }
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

    /// The [`BlobItem`] `path` names, `None` for a file deleted since the directory was read.
    fn item(&self, path: PathBuf) -> Option<Result<BlobItem, StoreError>> {
        let name = path.file_name()?.to_str()?;
        if name.ends_with(".tmp") {
            return self.stray(&path, name.to_string(), BlobStrayKind::Temp);
        }
        let Some((tier, hash)) = BlobTier::parse_file_name(name) else {
            let kind = if is_legacy_blob_name(name) {
                BlobStrayKind::Legacy
            } else {
                BlobStrayKind::Unknown
            };
            return self.stray(&path, name.to_string(), kind);
        };
        let stem = &name[..name.len() - tier.suffix().len()];
        // Whether this file is where the current layout puts a blob, without building its path for
        // every blob the sweep visits. Any other placement is the twin of one that is in place.
        let sharded = crate::store_blob_layout::uses_sharded_layout();
        let placed_here = match path.parent() {
            Some(parent) if parent == self.dir => !sharded,
            Some(parent) => {
                sharded
                    && parent.parent() == Some(self.dir.as_path())
                    && parent.file_name().and_then(|name| name.to_str()) == stem.get(..2)
            }
            None => false,
        };
        if !placed_here && blob_path(&self.dir, stem, tier.suffix()).is_file() {
            // A copy of a blob that is in place, left by a release of the other layout.
            return self.stray(&path, name.to_string(), BlobStrayKind::DisplacedTwin);
        }
        entry(&path).map(move |entry| {
            entry.map(|(size, touched)| {
                BlobItem::Blob(BlobEntry {
                    tier,
                    hash,
                    size,
                    touched,
                })
            })
        })
    }

    /// A stray item for `path`, `None` when it was deleted since the listing.
    fn stray(&self, path: &Path, name: String, kind: BlobStrayKind) -> Option<Result<BlobItem, StoreError>> {
        entry(path).map(|entry| {
            entry.map(|(size, touched)| {
                BlobItem::Stray(BlobStray {
                    name,
                    size,
                    touched,
                    kind,
                })
            })
        })
    }

    /// The paths a stray can occupy: the namespace directory and the bucket its name's first two
    /// characters name. A twin only ever sits in the layout this release does not use.
    fn stray_paths(&self, stray: &BlobStray) -> Vec<PathBuf> {
        if stray.kind == BlobStrayKind::DisplacedTwin
            && let Some((tier, hash)) = BlobTier::parse_file_name(&stray.name)
        {
            return vec![displaced_blob_path(&self.dir, &hex(&hash), tier.suffix())];
        }
        let mut paths = vec![self.dir.join(&stray.name)];
        if let Some(bucket) = stray.name.get(..2) {
            paths.push(self.dir.join(bucket).join(&stray.name));
        }
        paths
    }
}

/// The metadata of a blob file as `(size, last write)`, `None` when it was deleted since the listing.
fn entry(path: &Path) -> Option<Result<(u64, SystemTime), StoreError>> {
    match std::fs::metadata(path) {
        Ok(meta) => Some(Ok((meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)))),
        // Gone since the directory was read: a concurrent delete, not damage.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => Some(Err(io_error(path.to_path_buf(), source))),
    }
}

/// Whether `name` is a blob of the split-tier format releases before 0.9 wrote.
fn is_legacy_blob_name(name: &str) -> bool {
    [".l1.msgpack", ".l2.msgpack"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .is_some_and(|stem| from_hex(stem).is_some())
}

fn remove_if_exists(path: &Path) -> Result<(), StoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_error(path.to_path_buf(), source)),
    }
}

fn io_error(path: PathBuf, source: std::io::Error) -> StoreError {
    StoreError::Io { path, source }
}

/// Up to `max` leading bytes of `path`, with the file's full length, or `None` when it is absent.
fn read_prefix_bytes(path: &Path, max: usize) -> Result<Option<(Vec<u8>, usize)>, StoreError> {
    use std::io::Read as _;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_error(path.to_path_buf(), source)),
    };
    let total = file
        .metadata()
        .map_err(|source| io_error(path.to_path_buf(), source))?
        .len();
    let total = usize::try_from(total).map_err(|_| crate::store_blob_codec::corrupt_blob(path))?;
    let mut head = Vec::with_capacity(max.min(total));
    file.take(max as u64)
        .read_to_end(&mut head)
        .map_err(|source| io_error(path.to_path_buf(), source))?;
    #[cfg(all(feature = "code-search", test))]
    crate::store_blob::note_chunk_peek_read();
    Ok(Some((head, total)))
}

impl BlobStore for FsBlobStore {
    fn get(&self, tier: BlobTier, hash: &Hash) -> Result<Option<Vec<u8>>, StoreError> {
        let hash_hex = hex(hash);
        let placed = blob_path(&self.dir, &hash_hex, tier.suffix());
        if let Some(bytes) = read_if_exists(&placed)? {
            // An interrupted put leaves a prefix at the final name. It carries a self-described
            // length in its envelope, so it is refused here rather than served as a blob.
            return Ok(blob_bytes_complete(&bytes).then_some(bytes));
        }
        match read_if_exists(&locate_after_miss(&self.dir, &hash_hex, tier.suffix()))? {
            Some(bytes) if blob_bytes_complete(&bytes) => Ok(Some(bytes)),
            Some(_) | None => Ok(None),
        }
    }

    fn read_prefix(&self, tier: BlobTier, hash: &Hash, max: usize) -> Result<Option<(Vec<u8>, usize)>, StoreError> {
        let hash_hex = hex(hash);
        // The other layout is looked up (and a blob moved into place) only when the open in place
        // finds nothing; building both paths up front cost a `stat` for every blob in place.
        if let Some(found) = read_prefix_bytes(&blob_path(&self.dir, &hash_hex, tier.suffix()), max)? {
            return Ok(Some(found));
        }
        read_prefix_bytes(&locate_after_miss(&self.dir, &hash_hex, tier.suffix()), max)
    }

    fn put(&self, tier: BlobTier, hash: &Hash, bytes: &[u8]) -> Result<(), StoreError> {
        // The scanner's hot write: create the blob at its final name and write it there, rather
        // than stage a temp file and rename it. `get` hides a prefix an interrupted write leaves
        // (see [`blob_bytes_complete`]), and a taken name is replaced whole by the atomic path.
        write_blob_bytes(blob_path(&self.dir, &hex(hash), tier.suffix()), bytes)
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

    fn items(&self) -> Box<dyn Iterator<Item = Result<BlobItem, StoreError>> + '_> {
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
                    let item = self.item(path);
                    *ended = matches!(item, Some(Err(_)));
                    Some(item)
                })
                .flatten(),
        )
    }

    fn delete_stray(&self, stray: &BlobStray) -> Result<(), StoreError> {
        for path in self.stray_paths(stray) {
            remove_if_exists(&path)?;
        }
        Ok(())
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

impl crate::store::Store {
    /// The filesystem namespace directory of the blob cache.
    #[allow(deprecated)] // the accessor is the replacement for the deprecated field it reads
    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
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
