//! A per-pass memo of the file-system probes the specifier resolvers make.
//!
//! A cross-file stitch resolves every importer of the repository, and each resolution stats the same
//! few candidates again and again: tens of thousands of importers probe `util/index.ts`, every
//! `tsconfig.json` ancestor and every `package.json`. The answers cannot change inside one pass, so
//! the first probe of a path asks the file system and every later one, from any worker thread, is
//! served from memory.
//!
//! The cache belongs to one stitch and is dropped with it, never held process-wide: a pass observes
//! the file system as of its own start, and a path that appears between two passes is seen by the
//! second. The memo only spares the system call. The resolvers still record every path they consult
//! in the importer's probe set, hit or miss, so the rows they write are the same with the cache as
//! without it.
//!
//! Existence probes are answered from a listing of the parent directory ([`DirListing`]): one
//! `read_dir` per directory settles every candidate name in it, and the many names that do not exist
//! cost no `stat`. A name the listing cannot settle (a symlink, a case-folded near match) is `stat`ed
//! as before, so the answers are the ones the `stat`s give.
//!
//! Only a successful answer or a definite absence is kept (`NotFound`, or `NotADirectory` for a path
//! beneath a regular file, such as the `tsconfig.json` oxc looks for under the importer itself); any
//! other error (permissions, an I/O fault) is returned to the caller each time, never remembered.
//! Each memo holds at most [`MAX_ENTRIES`] paths and [`MAX_BYTES`] of path and value bytes; past
//! either, probes still answer, they are just not kept. The byte bound is the one that matters for
//! the file-content memo, whose values are whole files.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use ahash::AHashMap;

use super::dir_listing::{DirListing, Lookup};
#[cfg(feature = "code-intel-js")]
use super::js_workspace::Workspace;
#[cfg(feature = "code-intel-js")]
use crate::intel::resolver_io::{self, Coverage};

/// Paths one memo keeps. A repository of 100k importers probes a few hundred thousand distinct
/// paths; the bound keeps a pathological tree from growing the memo without limit.
pub(crate) const MAX_ENTRIES: usize = 1 << 20;

/// Bytes one memo keeps, summed over its path keys and values. Bounds the memo by memory rather than
/// by count, so a memo of whole files or of long paths cannot grow past it however many it holds.
pub(crate) const MAX_BYTES: usize = 64 << 20;

/// Bytes all the memos of one cache keep together. Each memo is bounded by [`MAX_BYTES`] alone, but
/// a cache holds up to eight of them, so their sum must be bounded too: the memos of a large
/// repository fill at the same time, and the sum is what the process holds.
pub(crate) const MAX_TOTAL_BYTES: usize = 192 << 20;

/// A byte allowance several memos draw from.
pub(crate) struct SharedBytes {
    used: AtomicUsize,
    cap: usize,
}

impl SharedBytes {
    pub(crate) fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicUsize::new(0),
            cap,
        })
    }

    /// Take `bytes` from the allowance, or refuse (taking nothing) when that would pass the cap.
    fn try_take(&self, bytes: usize) -> bool {
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|next| *next <= self.cap)
            })
            .is_ok()
    }

    #[cfg(test)]
    fn give_back(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }
}

/// Bookkeeping bytes a kept entry costs beyond its path and value.
const ENTRY_OVERHEAD: usize = 64;

/// How many times larger a parsed JSON tree is than the text it came from, as an upper estimate.
#[cfg(feature = "code-intel-js")]
const PARSED_JSON_FACTOR: usize = 8;

/// Independent locks a memo spreads its paths over, so concurrent workers rarely contend.
const SHARDS: usize = 16;

/// Whether an error kind says the path cannot exist, so the answer holds for the rest of the pass.
fn is_definite_absence(kind: io::ErrorKind) -> bool {
    matches!(kind, io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// The memo of one kind of probe. `None` stands for a path that does not exist.
struct Memo<V> {
    shards: Vec<RwLock<AHashMap<PathBuf, Option<V>>>>,
    entries: AtomicUsize,
    /// Bytes held by the kept entries, by `weigh` and the path lengths.
    bytes: AtomicUsize,
    /// Probes that reached the file system.
    misses: AtomicU64,
    /// A disabled memo asks the file system every time: the reference for the cached behaviour.
    enabled: bool,
    cap: usize,
    byte_cap: usize,
    /// Bytes a value holds beyond its inline size.
    weigh: fn(&V) -> usize,
    /// The allowance this memo shares with its siblings, if it has one.
    pool: Option<Arc<SharedBytes>>,
}

impl<V: Clone> Memo<V> {
    fn new(enabled: bool) -> Self {
        Self::with_caps(enabled, MAX_ENTRIES, MAX_BYTES, |_| 0)
    }

    fn weighted(enabled: bool, weigh: fn(&V) -> usize) -> Self {
        Self::with_caps(enabled, MAX_ENTRIES, MAX_BYTES, weigh)
    }

    #[cfg(test)]
    fn with_cap(enabled: bool, cap: usize) -> Self {
        Self::with_caps(enabled, cap, MAX_BYTES, |_| 0)
    }

    fn with_caps(enabled: bool, cap: usize, byte_cap: usize, weigh: fn(&V) -> usize) -> Self {
        Self {
            bytes: AtomicUsize::new(0),
            byte_cap,
            weigh,
            shards: (0..SHARDS).map(|_| RwLock::new(AHashMap::new())).collect(),
            entries: AtomicUsize::new(0),
            misses: AtomicU64::new(0),
            enabled,
            cap,
            pool: None,
        }
    }

    /// This memo, drawing its bytes from `pool` as well as from its own cap.
    fn pooled(mut self, pool: &Arc<SharedBytes>) -> Self {
        self.pool = Some(Arc::clone(pool));
        self
    }

    fn shard(&self, path: &Path) -> &RwLock<AHashMap<PathBuf, Option<V>>> {
        let hash = ahash::RandomState::with_seeds(1, 2, 3, 4).hash_one(path);
        let index = usize::try_from(hash % SHARDS as u64).unwrap_or(0);
        &self.shards[index]
    }

    fn entry_weight(&self, path: &Path, value: &Option<V>) -> usize {
        ENTRY_OVERHEAD + path.as_os_str().len() + value.as_ref().map_or(0, self.weigh)
    }

    /// Keep `kept` for `path` unless the memo is full. The room is reserved on the shared counters
    /// under the shard lock before the entry is inserted, so concurrent misses cannot together
    /// exceed either cap.
    fn admit(&self, shard: &RwLock<AHashMap<PathBuf, Option<V>>>, path: &Path, kept: Option<V>) {
        let weight = self.entry_weight(path, &kept);
        let mut shard = shard.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if shard.contains_key(path) {
            return;
        }
        let held_entries = self.entries.fetch_add(1, Ordering::Relaxed);
        let held_bytes = self.bytes.fetch_add(weight, Ordering::Relaxed);
        let over_own_caps = held_entries >= self.cap || held_bytes.saturating_add(weight) > self.byte_cap;
        if over_own_caps || self.pool.as_ref().is_some_and(|pool| !pool.try_take(weight)) {
            self.entries.fetch_sub(1, Ordering::Relaxed);
            self.bytes.fetch_sub(weight, Ordering::Relaxed);
            return;
        }
        shard.insert(path.to_path_buf(), kept);
    }

    /// The memoised answer for `path`, or `probe`'s, which is then kept.
    fn get_or_probe(&self, path: &Path, probe: impl FnOnce() -> io::Result<V>) -> io::Result<V> {
        if !self.enabled {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return probe();
        }
        let shard = self.shard(path);
        let known = shard
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .cloned();
        if let Some(known) = known {
            return known.ok_or_else(|| io::ErrorKind::NotFound.into());
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let result = probe();
        let kept = match &result {
            Ok(value) => Some(Some(value.clone())),
            Err(error) if is_definite_absence(error.kind()) => Some(None),
            Err(_) => None,
        };
        if let Some(kept) = kept {
            self.admit(shard, path, kept);
        }
        result
    }
}

/// The probe memos one stitch shares between its resolvers and worker threads.
pub(crate) struct FsProbeCache {
    /// Whether anything is remembered. A cache that is not asks the file system every time.
    enabled: bool,
    /// The directory listings existence probes are answered from.
    listings: Memo<Arc<DirListing>>,
    #[cfg(feature = "code-intel-stack")]
    is_file: Memo<bool>,
    #[cfg(feature = "code-intel-js")]
    metadata: Memo<oxc_resolver::FileMetadata>,
    #[cfg(feature = "code-intel-js")]
    symlink_metadata: Memo<oxc_resolver::FileMetadata>,
    #[cfg(feature = "code-intel-js")]
    canonical: Memo<PathBuf>,
    #[cfg(feature = "code-intel-js")]
    reads: Memo<std::sync::Arc<[u8]>>,
    /// The parsed `package.json` files of workspace packages, by path.
    #[cfg(feature = "code-intel-js")]
    manifests: Memo<Manifest>,
    /// The workspace packages of the repository the stitch runs over, found by one walk shared by
    /// every worker, with the root it was found under.
    #[cfg(feature = "code-intel-js")]
    workspace: std::sync::OnceLock<(PathBuf, Arc<Workspace>)>,
}

/// A `package.json` as one read left it: its parse and the digest recorded for the read.
#[cfg(feature = "code-intel-js")]
#[derive(Clone)]
struct Manifest {
    value: Option<Arc<serde_json::Value>>,
    hash: resolver_io::Hash,
    /// The estimated bytes the parsed tree holds, for the memo's byte budget.
    parsed_bytes: usize,
}

impl Default for FsProbeCache {
    fn default() -> Self {
        Self::with_enabled(true)
    }
}

impl FsProbeCache {
    fn with_enabled(enabled: bool) -> Self {
        Self::with_pool(enabled, &SharedBytes::new(MAX_TOTAL_BYTES))
    }

    fn with_pool(enabled: bool, pool: &Arc<SharedBytes>) -> Self {
        Self {
            enabled,
            listings: Memo::weighted(enabled, |listing: &Arc<DirListing>| listing.heap_bytes()).pooled(pool),
            #[cfg(feature = "code-intel-stack")]
            is_file: Memo::new(enabled).pooled(pool),
            #[cfg(feature = "code-intel-js")]
            metadata: Memo::new(enabled).pooled(pool),
            #[cfg(feature = "code-intel-js")]
            symlink_metadata: Memo::new(enabled).pooled(pool),
            #[cfg(feature = "code-intel-js")]
            canonical: Memo::new(enabled).pooled(pool),
            #[cfg(feature = "code-intel-js")]
            reads: Memo::weighted(enabled, |bytes: &std::sync::Arc<[u8]>| bytes.len()).pooled(pool),
            #[cfg(feature = "code-intel-js")]
            manifests: Memo::weighted(enabled, |manifest: &Manifest| manifest.parsed_bytes).pooled(pool),
            #[cfg(feature = "code-intel-js")]
            workspace: std::sync::OnceLock::new(),
        }
    }

    /// What the listing of `path`'s directory says about `path`: [`Lookup::Unknown`] when it cannot
    /// settle the question (or the cache is off), and the caller asks the file system.
    fn lookup(&self, path: &Path) -> Lookup {
        let ends_in_separator = path.as_os_str().as_encoded_bytes().last() == Some(&b'/');
        let (Some(parent), Some(name)) = (
            path.parent().filter(|parent| !parent.as_os_str().is_empty()),
            path.file_name().and_then(|name| name.to_str()),
        ) else {
            return Lookup::Unknown;
        };
        if !self.enabled || ends_in_separator {
            return Lookup::Unknown;
        }
        match self
            .listings
            .get_or_probe(parent, || DirListing::read(parent).map(Arc::new))
        {
            Ok(listing) => listing.lookup(name),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Lookup::Absent,
            Err(_) => Lookup::Unknown,
        }
    }

    /// Whether the directory listing proves nothing exists at `path`.
    #[cfg(feature = "code-intel-js")]
    fn is_listed_absent(&self, path: &Path) -> bool {
        self.lookup(path) == Lookup::Absent
    }

    /// How many directories were listed.
    #[cfg(all(test, feature = "code-intel-stack"))]
    pub(crate) fn listing_reads(&self) -> u64 {
        self.listings.misses.load(Ordering::Relaxed)
    }

    /// A cache that remembers nothing, so every probe reaches the file system, as it did before the
    /// memo existed. The sequential reference of the parity tests.
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self::with_enabled(false)
    }

    /// Whether `path` is a regular file (symlinks followed), as [`Path::is_file`].
    #[cfg(feature = "code-intel-stack")]
    pub(crate) fn is_file(&self, path: &Path) -> bool {
        self.is_file
            .get_or_probe(path, || match self.lookup(path) {
                Lookup::File => Ok(true),
                Lookup::Dir | Lookup::Absent => Ok(false),
                Lookup::Unknown => std::fs::metadata(path).map(|meta| meta.is_file()),
            })
            .unwrap_or(false)
    }

    /// How many probes reached the file system.
    #[cfg(all(test, feature = "code-intel-stack"))]
    pub(crate) fn fs_calls(&self) -> u64 {
        #[cfg(feature = "code-intel-stack")]
        let calls = self.is_file.misses.load(Ordering::Relaxed);
        #[cfg(not(feature = "code-intel-stack"))]
        let calls = 0;
        #[cfg(feature = "code-intel-js")]
        let calls = calls
            + self.metadata.misses.load(Ordering::Relaxed)
            + self.symlink_metadata.misses.load(Ordering::Relaxed)
            + self.canonical.misses.load(Ordering::Relaxed)
            + self.reads.misses.load(Ordering::Relaxed);
        calls
    }
}

#[cfg(feature = "code-intel-js")]
impl FsProbeCache {
    /// `probe`'s `metadata` of `path`, asked once per pass.
    pub(crate) fn metadata(
        &self,
        path: &Path,
        probe: impl FnOnce() -> io::Result<oxc_resolver::FileMetadata>,
    ) -> io::Result<oxc_resolver::FileMetadata> {
        self.metadata.get_or_probe(path, || {
            if self.is_listed_absent(path) {
                return Err(io::ErrorKind::NotFound.into());
            }
            probe()
        })
    }

    /// `probe`'s `symlink_metadata` of `path`, asked once per pass.
    pub(crate) fn symlink_metadata(
        &self,
        path: &Path,
        probe: impl FnOnce() -> io::Result<oxc_resolver::FileMetadata>,
    ) -> io::Result<oxc_resolver::FileMetadata> {
        self.symlink_metadata.get_or_probe(path, || {
            if self.is_listed_absent(path) {
                return Err(io::ErrorKind::NotFound.into());
            }
            probe()
        })
    }

    /// `probe`'s canonical form of `path`, asked once per pass.
    pub(crate) fn canonicalize(&self, path: &Path, probe: impl FnOnce() -> io::Result<PathBuf>) -> io::Result<PathBuf> {
        self.canonical.get_or_probe(path, probe)
    }

    /// The bytes of the file at `path`, read once per pass.
    pub(crate) fn read(
        &self,
        path: &Path,
        probe: impl FnOnce() -> io::Result<std::sync::Arc<[u8]>>,
    ) -> io::Result<std::sync::Arc<[u8]>> {
        self.reads.get_or_probe(path, probe)
    }

    /// The parsed `package.json` at `path`, `None` when it is missing or not JSON. The file is read
    /// and parsed once per pass; the read is recorded on every call, as [`resolver_io::read`] does.
    pub(crate) fn manifest(&self, path: &Path) -> Option<Arc<serde_json::Value>> {
        let read = self.manifests.get_or_probe(path, || {
            let bytes = std::fs::read(path)?;
            Ok(Manifest {
                value: serde_json::from_slice(&bytes).ok().map(Arc::new),
                hash: resolver_io::digest(&bytes),
                parsed_bytes: bytes.len().saturating_mul(PARSED_JSON_FACTOR),
            })
        });
        resolver_io::note_read_hash(
            path,
            read.as_ref().ok().map(|manifest| manifest.hash),
            Coverage::Unprobed,
        );
        read.ok().and_then(|manifest| manifest.value)
    }

    /// The workspace packages under `root`. The walk that finds them runs once per pass however
    /// many workers ask; a cache that remembers nothing, or a different `root`, walks again.
    pub(crate) fn workspace(&self, root: &Path) -> Arc<Workspace> {
        if !self.enabled {
            return Arc::new(Workspace::discover(root));
        }
        let (found_under, workspace) = self
            .workspace
            .get_or_init(|| (root.to_path_buf(), Arc::new(Workspace::discover(root))));
        if found_under.as_path() == root {
            Arc::clone(workspace)
        } else {
            Arc::new(Workspace::discover(root))
        }
    }
}

#[cfg(test)]
#[path = "resolver_fs_cache_tests.rs"]
mod tests;
