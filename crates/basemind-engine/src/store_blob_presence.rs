//! An in-memory answer to "is this blob in place", so an unchanged-file check does not `stat` it.
//!
//! The scanner asks whether the blobs of a file are present for every file of the tree, and a
//! no-change rescan of a large repository made two `stat`s a file for it. Here the directory that
//! holds a blob (a bucket of the sharded layout, or the namespace directory of the flat one) is
//! listed once into a set of file names, and a name in the set is present without a filesystem call.
//!
//! The set only ever answers "yes". A name that is not in it is looked up on the filesystem
//! ([`locate_existing`], which also moves a blob of the other layout into place), so a blob written
//! after the listing, by this process or another, is still found; a found blob joins the set.
//! Writes by this process add their name ([`BlobPresence::note_written`]).
//!
//! A deletion is the hazard of a positive cache. The sweeps of this process forget their directory
//! ([`invalidate_dir`], [`InvalidateOnDrop`]); a deletion by another process is bounded by
//! [`LISTING_TTL`], after which a listing is taken again. The sweeps remove only blobs no index
//! references, which a scan never skips a file over. The cache holds at most [`MAX_LISTINGS`]
//! listings, 256 buckets of the sharded layout at most.
//!
//! The torn-blob guard does not use this: it reads the blob (`Store::filemap_blob_is_intact`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use crate::store_blob_layout::{blob_path, locate_existing, other_layout_present};

/// How long a directory listing is trusted before it is taken again, so a blob another process
/// deleted does not stay "present" for a long-lived process.
const LISTING_TTL: Duration = Duration::from_secs(60);

/// The most directory listings held at once; a cache that would hold more is emptied first.
const MAX_LISTINGS: usize = 512;

struct Listing {
    taken: Instant,
    names: HashSet<String>,
}

impl Listing {
    fn is_fresh(&self) -> bool {
        self.taken.elapsed() < LISTING_TTL
    }
}

/// The presence cache of one blob namespace directory. Shared by every thread of a scan.
pub struct BlobPresence {
    dir: PathBuf,
    listings: RwLock<HashMap<PathBuf, Listing>>,
    listed: AtomicU64,
    probed: AtomicU64,
    /// Whether the namespace holds blobs of the layout this binary does not use, and when that was
    /// read. Without any, an absent blob needs no probe of the other layout.
    other_layout: Mutex<Option<(Instant, bool)>>,
}

/// One cache per blob directory in the process, so a sweep that holds only the directory reaches
/// the cache a store reads through.
static REGISTRY: LazyLock<Mutex<HashMap<PathBuf, Weak<BlobPresence>>>> = LazyLock::new(Mutex::default);

impl BlobPresence {
    fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            listings: RwLock::new(HashMap::new()),
            listed: AtomicU64::new(0),
            probed: AtomicU64::new(0),
            other_layout: Mutex::new(None),
        }
    }

    /// The cache for the blob directory `dir`, shared with every other holder of it in the process.
    pub fn shared(dir: &Path) -> Arc<Self> {
        let mut registry = REGISTRY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cache) = registry.get(dir).and_then(Weak::upgrade) {
            return cache;
        }
        registry.retain(|_, cache| cache.strong_count() > 0);
        let cache = Arc::new(Self::new(dir));
        registry.insert(dir.to_path_buf(), Arc::downgrade(&cache));
        cache
    }

    /// Whether the blob `<hash_hex><suffix>` is present in this binary's layout (a blob of the other
    /// layout is moved into place first). A name in a fresh listing costs no filesystem call; any
    /// other name is checked on the filesystem and, when found, remembered.
    pub fn contains(&self, hash_hex: &str, suffix: &str) -> bool {
        let placed = blob_path(&self.dir, hash_hex, suffix);
        let (Some(bucket), Some(name)) = (placed.parent(), placed.file_name().and_then(|name| name.to_str())) else {
            return self.probe(hash_hex, suffix);
        };
        if self.is_listed(bucket, name) {
            return true;
        }
        let found = self.probe(hash_hex, suffix);
        if found {
            self.remember(bucket, name);
        }
        found
    }

    /// Record that this process wrote `path`, so the next check of it needs no filesystem call.
    pub fn note_written(&self, path: &Path) {
        if let (Some(bucket), Some(name)) = (path.parent(), path.file_name().and_then(|name| name.to_str())) {
            self.remember(bucket, name);
        }
    }

    /// [`Self::note_written`] for a blob named by its content hash rather than its full path.
    pub fn note_written_hex(&self, hash_hex: &str, suffix: &str) {
        self.note_written(&blob_path(&self.dir, hash_hex, suffix));
    }

    /// Forget every listing: the next check of each directory lists it again.
    pub fn invalidate(&self) {
        self.listings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// How many directory listings this cache has read.
    #[cfg(test)]
    pub(crate) fn listings_read(&self) -> u64 {
        self.listed.load(Ordering::Relaxed)
    }

    /// How many checks fell through to the filesystem.
    #[cfg(test)]
    pub(crate) fn filesystem_probes(&self) -> u64 {
        self.probed.load(Ordering::Relaxed)
    }

    /// One filesystem probe in place, plus one in the other layout only when the namespace holds
    /// blobs of it. The probe's own answer is the result: no second `stat` confirms it.
    fn probe(&self, hash_hex: &str, suffix: &str) -> bool {
        self.probed.fetch_add(1, Ordering::Relaxed);
        locate_existing(&self.dir, hash_hex, suffix, self.other_layout_possible()).is_some()
    }

    /// Whether a blob may lie in the other layout, re-read once the [`LISTING_TTL`] has passed so a
    /// release of the other layout that starts writing there is noticed.
    fn other_layout_possible(&self) -> bool {
        let mut cached = self
            .other_layout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((read, possible)) = *cached
            && read.elapsed() < LISTING_TTL
        {
            return possible;
        }
        let possible = other_layout_present(&self.dir);
        *cached = Some((Instant::now(), possible));
        possible
    }

    fn is_listed(&self, bucket: &Path, name: &str) -> bool {
        {
            let listings = self.listings.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(listing) = listings.get(bucket).filter(|listing| listing.is_fresh()) {
                return listing.names.contains(name);
            }
        }
        let names = self.list(bucket);
        let present = names.contains(name);
        let mut listings = self.listings.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if listings.len() >= MAX_LISTINGS {
            listings.clear();
        }
        listings.insert(
            bucket.to_path_buf(),
            Listing {
                taken: Instant::now(),
                names,
            },
        );
        present
    }

    /// The file names in `bucket`. A directory that cannot be read lists as empty: every check of it
    /// then falls through to the filesystem, which is the answer without the cache.
    fn list(&self, bucket: &Path) -> HashSet<String> {
        self.listed.fetch_add(1, Ordering::Relaxed);
        crate::fs_call_stats::note(crate::fs_call_stats::FsCall::PresenceListing);
        let Ok(entries) = std::fs::read_dir(bucket) else {
            return HashSet::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect()
    }

    fn remember(&self, bucket: &Path, name: &str) {
        let mut listings = self.listings.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(listing) = listings.get_mut(bucket) {
            listing.names.insert(name.to_string());
        }
    }
}

/// Forget the listings of the blob directory `dir`, if a cache for it exists: the blobs under it
/// were deleted.
pub fn invalidate_dir(dir: &Path) {
    let cache = REGISTRY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(dir)
        .and_then(Weak::upgrade);
    if let Some(cache) = cache {
        cache.invalidate();
    }
}

/// Forgets the listings of a blob directory when dropped, on every exit path of a sweep.
pub struct InvalidateOnDrop<'a>(pub &'a Path);

impl Drop for InvalidateOnDrop<'_> {
    fn drop(&mut self) {
        invalidate_dir(self.0);
    }
}

#[cfg(test)]
#[path = "store_blob_presence_tests.rs"]
mod tests;
