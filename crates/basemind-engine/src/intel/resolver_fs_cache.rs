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
//! Only a successful answer or a definite `NotFound` is kept; any other error (permissions, an I/O
//! fault) is returned to the caller each time, never remembered. Each memo holds at most
//! [`MAX_ENTRIES`] paths; past that, probes still answer, they are just not kept.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use ahash::AHashMap;

use super::dir_listing::{DirListing, Lookup};
#[cfg(feature = "code-intel-js")]
use super::js_workspace::Workspace;
#[cfg(feature = "code-intel-js")]
use crate::intel::resolver_io::{self, Coverage};

/// Paths one memo keeps. A repository of 100k importers probes a few hundred thousand distinct
/// paths; the bound keeps a pathological tree from growing the memo without limit.
pub(crate) const MAX_ENTRIES: usize = 1 << 20;

/// Independent locks a memo spreads its paths over, so concurrent workers rarely contend.
const SHARDS: usize = 16;

/// The memo of one kind of probe. `None` stands for a path that does not exist.
struct Memo<V> {
    shards: Vec<RwLock<AHashMap<PathBuf, Option<V>>>>,
    entries: AtomicUsize,
    /// Probes that reached the file system.
    misses: AtomicU64,
    /// A disabled memo asks the file system every time: the reference for the cached behaviour.
    enabled: bool,
    cap: usize,
}

impl<V: Clone> Memo<V> {
    fn new(enabled: bool) -> Self {
        Self::with_cap(enabled, MAX_ENTRIES)
    }

    fn with_cap(enabled: bool, cap: usize) -> Self {
        Self {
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
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
        };
        if let Some(kept) = kept
            && self.entries.load(Ordering::Relaxed) < self.cap
        {
            let mut shard = shard.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            if shard.insert(path.to_path_buf(), kept).is_none() {
                self.entries.fetch_add(1, Ordering::Relaxed);
            }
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
}

impl Default for FsProbeCache {
    fn default() -> Self {
        Self::with_enabled(true)
    }
}

impl FsProbeCache {
    fn with_enabled(enabled: bool) -> Self {
        Self {
            enabled,
            listings: Memo::new(enabled),
            #[cfg(feature = "code-intel-stack")]
            is_file: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            metadata: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            symlink_metadata: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            canonical: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            reads: Memo::new(enabled),
            #[cfg(feature = "code-intel-js")]
            manifests: Memo::new(enabled),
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
    #[cfg(test)]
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
    pub(super) fn workspace(&self, root: &Path) -> Arc<Workspace> {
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
