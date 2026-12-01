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
//! Only a successful answer or a definite absence is kept (`NotFound`, or `NotADirectory` for a path
//! beneath a regular file, such as the `tsconfig.json` oxc looks for under the importer itself); any
//! other error (permissions, an I/O fault) is returned to the caller each time, never remembered.
//! Each memo holds at most [`MAX_ENTRIES`] paths and [`MAX_BYTES`] of path and value bytes; past
//! either, probes still answer, they are just not kept. The byte bound is the one that matters for
//! the file-content memo, whose values are whole files.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use ahash::AHashMap;

/// Paths one memo keeps. A repository of 100k importers probes a few hundred thousand distinct
/// paths; the bound keeps a pathological tree from growing the memo without limit.
pub(crate) const MAX_ENTRIES: usize = 1 << 20;

/// Bytes one memo keeps, summed over its path keys and values. Bounds the memo by memory rather than
/// by count, so a memo of whole files or of long paths cannot grow past it however many it holds.
pub(crate) const MAX_BYTES: usize = 64 << 20;

/// Bookkeeping bytes a kept entry costs beyond its path and value.
const ENTRY_OVERHEAD: usize = 64;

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
        }
    }

    fn shard(&self, path: &Path) -> &RwLock<AHashMap<PathBuf, Option<V>>> {
        let hash = ahash::RandomState::with_seeds(1, 2, 3, 4).hash_one(path);
        let index = usize::try_from(hash % SHARDS as u64).unwrap_or(0);
        &self.shards[index]
    }

    fn entry_weight(&self, path: &Path, value: &Option<V>) -> usize {
        ENTRY_OVERHEAD + path.as_os_str().len() + value.as_ref().map_or(0, self.weigh)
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
            let weight = self.entry_weight(path, &kept);
            if self.entries.load(Ordering::Relaxed) < self.cap
                && self.bytes.load(Ordering::Relaxed).saturating_add(weight) <= self.byte_cap
            {
                let mut shard = shard.write().unwrap_or_else(std::sync::PoisonError::into_inner);
                if shard.insert(path.to_path_buf(), kept).is_none() {
                    self.entries.fetch_add(1, Ordering::Relaxed);
                    self.bytes.fetch_add(weight, Ordering::Relaxed);
                }
            }
        }
        result
    }
}

/// The probe memos one stitch shares between its resolvers and worker threads.
pub(crate) struct FsProbeCache {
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
}

impl Default for FsProbeCache {
    fn default() -> Self {
        Self::with_enabled(true)
    }
}

impl FsProbeCache {
    fn with_enabled(enabled: bool) -> Self {
        Self {
            #[cfg(feature = "code-intel-stack")]
            is_file: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            metadata: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            symlink_metadata: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            canonical: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            reads: Memo::weighted(enabled, |bytes| bytes.len()),
        }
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
            .get_or_probe(path, || std::fs::metadata(path).map(|meta| meta.is_file()))
            .unwrap_or(false)
    }

    /// How many probes reached the file system.
    #[cfg(test)]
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
        self.metadata.get_or_probe(path, probe)
    }

    /// `probe`'s `symlink_metadata` of `path`, asked once per pass.
    pub(crate) fn symlink_metadata(
        &self,
        path: &Path,
        probe: impl FnOnce() -> io::Result<oxc_resolver::FileMetadata>,
    ) -> io::Result<oxc_resolver::FileMetadata> {
        self.symlink_metadata.get_or_probe(path, probe)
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
}

#[cfg(test)]
#[path = "resolver_fs_cache_tests.rs"]
mod tests;
