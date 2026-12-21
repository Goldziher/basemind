//! The files outside the index that a resolve pass reads, recorded as it reads them.
//!
//! A resolver depends on more than the indexed sources: `tsconfig.json` and the files it `extends`,
//! `package.json` manifests, workspace declarations, `Cargo.toml`, `go.mod`, the existence of
//! candidate files it probed, the listing of a package directory, and the ignore files that decide
//! which manifests a directory walk finds. None of these is in the file map, so a change to one is
//! invisible to the scan's own change set. Guessing the set by file name misses whatever has another
//! name or lives outside the scan roots; this module records the real set instead.
//!
//! Every such read in the resolvers goes through the helpers here ([`read`], [`read_to_string`],
//! [`is_file`], [`probe`], [`read_dir`], [`link`], [`walk`]). While a [`Recording`] is open, each
//! helper notes the path with what it saw: the content hash of a file it read, whether a probed file
//! exists, the listing hash of a directory, the target of a link. [`Recording::finish`] returns the
//! [`Recorded`] set, which the resolve state persists. A later scan re-observes exactly those paths
//! ([`Recorded::differs`]); any difference means a resolver would now see different input.
//!
//! The collector is process-wide because the passes that feed it run on a thread pool and the
//! readers are spread over a dozen modules; a pass opens one [`Recording`] and every helper call, on
//! any thread, lands in every open recording. Two scans of different repositories in one process then
//! record each other's reads: the set only grows, and an extra path costs a spurious wholesale pass,
//! never a missed one.
//!
//! The set is bounded ([`MAX_RECORDED_READS`], [`MAX_RECORDED_PROBES`]). A pass that overflows it
//! leaves a set marked [`Recorded::overflowed`], and the scan falls back to the wholesale pass every
//! time (`inputs_unbounded`).
//!
//! Limits: a file's observation is its content hash at the time it was read, so an edit between the
//! read and the next scan is caught, while the existence of a probed file is observed at probe time.
//! The ignore crate's own sources of rules other than the per-directory `.gitignore` / `.ignore`
//! files and `.git/info/exclude` are switched off in [`walk`] (the global excludes file and the
//! ignore files of the directories above the repository), so they cannot influence a walk.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use ahash::AHashMap;
use rayon::prelude::*;

/// Most recorded observations that carry a hash: files read, directory listings, links.
///
/// Sized for a monorepo: a tree of some 22 000 directories and 40 000 Python files outgrew a bound
/// of 20 000, and every whole-tree scan of it then re-resolved every file (`inputs_unbounded`),
/// minutes a scan of an unchanged tree spent holding the workspace's writer. A recorded read costs
/// about a hundred bytes in the record and one re-observation per scan, run in parallel.
pub(crate) const MAX_RECORDED_READS: usize = 200_000;

/// Most recorded existence probes of files that are not indexed.
pub(crate) const MAX_RECORDED_PROBES: usize = 1_000_000;

/// Bytes of a recorded hash.
pub(crate) const HASH_LEN: usize = 16;

/// A truncated blake3 digest.
pub(crate) type Hash = [u8; HASH_LEN];

/// Marks a key that is an absolute path rather than one relative to the repository root.
const ABSOLUTE_MARK: char = '\u{1}';

/// The ignore files a directory walk reads in every directory it enters.
const IGNORE_FILES: [&str; 2] = [".gitignore", ".ignore"];

/// The repo-relative ignore file the walk reads once at the root.
const GIT_EXCLUDE: &str = ".git/info/exclude";

/// The digest of `bytes` recorded for a file's content.
pub(crate) fn digest(bytes: &[u8]) -> Hash {
    let mut out = [0u8; HASH_LEN];
    out.copy_from_slice(&blake3::hash(bytes).as_bytes()[..HASH_LEN]);
    out
}

/// Whether the incremental pass already accounts for a path, which decides if its observation may
/// be refreshed without a wholesale pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Coverage {
    /// The resolver also records the path as a probe of the importer, so a change to it re-stitches
    /// exactly the importers that consulted it.
    Probed,
    /// Nothing ties the path to the importers that depend on it (a directory walk, a workspace
    /// manifest, an ignore file, a listing).
    Unprobed,
}

/// What kind of observation an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Class {
    /// A regular file: absent, present, or read with a content hash.
    File,
    /// A directory's listing.
    Dir,
    /// The canonical form of a path.
    Canon,
    /// The target of a symbolic link.
    Link,
}

impl Class {
    fn tag(self) -> u8 {
        match self {
            Self::File => 0,
            Self::Dir => 1,
            Self::Canon => 2,
            Self::Link => 3,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        Some(match tag {
            0 => Self::File,
            1 => Self::Dir,
            2 => Self::Canon,
            3 => Self::Link,
            _ => return None,
        })
    }
}

/// What a resolver saw at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// Not a readable regular file, an unreadable directory, a link that does not resolve.
    Absent,
    /// A regular file that was probed, not read.
    Present,
    /// The hash of the bytes read, the listing, or the link target.
    Hashed(Hash),
    /// Two observations in one pass disagreed: the path moved under the pass. Matches nothing.
    Unstable,
}

impl Seen {
    fn tag(self) -> u8 {
        match self {
            Self::Absent => 0,
            Self::Present => 1,
            Self::Hashed(_) => 2,
            Self::Unstable => 3,
        }
    }
}

/// One recorded path: what was seen, and whether the incremental pass covers a change to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Observation {
    pub(crate) seen: Seen,
    pub(crate) probed: bool,
}

impl Observation {
    fn fold(&mut self, newer: Self) {
        self.probed &= newer.probed;
        self.seen = match (self.seen, newer.seen) {
            (older, newer) if older == newer => older,
            (Seen::Present, hashed @ Seen::Hashed(_)) | (hashed @ Seen::Hashed(_), Seen::Present) => hashed,
            _ => Seen::Unstable,
        };
    }
}

/// Whether an observation of `class` is cheap to re-check and counts against the probe bound
/// rather than the read bound: an existence check, a link, a missing path.
fn counts_as_probe(class: Class, seen: Seen) -> bool {
    match class {
        Class::File => !matches!(seen, Seen::Hashed(_)),
        Class::Dir => matches!(seen, Seen::Absent),
        Class::Canon | Class::Link => true,
    }
}

type Key = (Class, String);

#[derive(Default)]
struct Collected {
    entries: AHashMap<Key, Observation>,
    reads: usize,
    probes: usize,
    overflow: bool,
}

struct ReadSet {
    root: PathBuf,
    canonical_root: Option<PathBuf>,
    indexed: Box<dyn Fn(&str) -> bool + Send + Sync>,
    collected: Mutex<Collected>,
}

impl ReadSet {
    fn key(&self, path: &Path) -> String {
        let relative = path.strip_prefix(&self.root).ok().or_else(|| {
            self.canonical_root
                .as_deref()
                .and_then(|root| path.strip_prefix(root).ok())
        });
        match relative.and_then(Path::to_str) {
            Some(rel) => rel.replace('\\', "/"),
            None => format!("{ABSOLUTE_MARK}{}", path.to_string_lossy()),
        }
    }

    fn note(&self, class: Class, path: &Path, seen: Seen, coverage: Coverage) {
        let key = self.key(path);
        // An indexed file's existence is part of the scan's own change set.
        if class == Class::File && seen == Seen::Present && !key.starts_with(ABSOLUTE_MARK) && (self.indexed)(&key) {
            return;
        }
        let observation = Observation {
            seen,
            probed: coverage == Coverage::Probed,
        };
        let mut guard = self.collected.lock().unwrap_or_else(PoisonError::into_inner);
        let collected = &mut *guard;
        if collected.overflow {
            return;
        }
        if let Some(known) = collected.entries.get_mut(&(class, key.clone())) {
            known.fold(observation);
            return;
        }
        let probe = counts_as_probe(class, seen);
        let (count, cap) = if probe {
            (&mut collected.probes, MAX_RECORDED_PROBES)
        } else {
            (&mut collected.reads, MAX_RECORDED_READS)
        };
        if *count >= cap {
            tracing::info!(
                bound = if probe { "probes" } else { "reads" },
                cap,
                "resolve pass: the resolver inputs outgrew the record; every whole-tree scan re-resolves every file \
                 (inputs_unbounded)"
            );
            collected.overflow = true;
            collected.entries.clear();
            return;
        }
        *count += 1;
        collected.entries.insert((class, key), observation);
    }
}

static ACTIVE: RwLock<Vec<Arc<ReadSet>>> = RwLock::new(Vec::new());

fn record(class: Class, path: &Path, seen: Seen, coverage: Coverage) {
    let active = ACTIVE.read().unwrap_or_else(PoisonError::into_inner);
    for set in active.iter() {
        set.note(class, path, seen, coverage);
    }
}

/// An open collection of what resolvers read. Dropping it stops the collection.
pub(crate) struct Recording(Arc<ReadSet>);

impl Recording {
    /// Start collecting. `indexed` says whether a repo-relative path is an indexed file, whose
    /// existence the scan's own change set already covers.
    pub(crate) fn begin(root: &Path, indexed: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        let set = Arc::new(ReadSet {
            root: root.to_path_buf(),
            canonical_root: fs::canonicalize(root).ok(),
            indexed: Box::new(indexed),
            collected: Mutex::default(),
        });
        ACTIVE
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::clone(&set));
        Self(set)
    }

    /// Stop collecting and return what was seen.
    pub(crate) fn finish(self) -> Recorded {
        let collected = std::mem::take(&mut *self.0.collected.lock().unwrap_or_else(PoisonError::into_inner));
        Recorded {
            entries: collected.entries.into_iter().collect(),
            overflow: collected.overflow,
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        ACTIVE
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|set| !Arc::ptr_eq(set, &self.0));
    }
}

/// The bytes of the file at `path`, recording what was read.
pub(crate) fn read(path: &Path, coverage: Coverage) -> io::Result<Vec<u8>> {
    let result = fs::read(path);
    note_read(path, result.as_ref().ok().map(Vec::as_slice), coverage);
    result
}

/// Record that a resolver read `path` and got `bytes` (`None` when the read failed), for a reader
/// that reaches the disk itself.
pub(crate) fn note_read(path: &Path, bytes: Option<&[u8]>, coverage: Coverage) {
    note_read_hash(path, bytes.map(digest), coverage);
}

/// [`note_read`] for a reader that kept the [`digest`] of the bytes it read rather than the bytes
/// (`None` when the read failed).
pub(crate) fn note_read_hash(path: &Path, hash: Option<Hash>, coverage: Coverage) {
    record(Class::File, path, hash.map_or(Seen::Absent, Seen::Hashed), coverage);
}

/// Whether `path` is a regular file, recording the answer.
#[cfg(test)]
pub(crate) fn is_file(path: &Path, coverage: Coverage) -> bool {
    let exists = path.is_file();
    probe(path, exists, coverage);
    exists
}

/// The text of the file at `path`, recording what was read.
pub(crate) fn read_to_string(path: &Path, coverage: Coverage) -> io::Result<String> {
    String::from_utf8(read(path, coverage)?)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"))
}

/// Record that a resolver found `path` to be (`exists`) or not be a regular file.
pub(crate) fn probe(path: &Path, exists: bool, coverage: Coverage) {
    record(
        Class::File,
        path,
        if exists { Seen::Present } else { Seen::Absent },
        coverage,
    );
}

/// Record the canonical form (`canonical`) or the link target (otherwise) a resolver got for
/// `path`; `target` is `None` when the lookup failed.
#[cfg(any(feature = "code-intel-js", test))]
pub(crate) fn link(path: &Path, target: Option<&Path>, canonical: bool, coverage: Coverage) {
    let class = if canonical { Class::Canon } else { Class::Link };
    let seen = target.map_or(Seen::Absent, |target| {
        Seen::Hashed(digest(target.to_string_lossy().as_bytes()))
    });
    record(class, path, seen, coverage);
}

/// Record one observation a resolver made outside this process: a component helper reports the
/// paths it read, and the host folds them into the pass's probe set here so an incremental
/// re-stitch sees them exactly as an in-process resolver's reads (ADR-0063, #848).
///
/// The component cannot say whether an importer probed the path, so every such observation is
/// [`Coverage::Unprobed`]: a change to it refreshes more than strictly necessary, never less.
pub(crate) fn note_external(class: Class, path: &Path, seen: Seen) {
    record(class, path, seen, Coverage::Unprobed);
}

/// The entries of the directory at `path`, recording its listing.
pub(crate) fn read_dir(path: &Path) -> io::Result<std::vec::IntoIter<io::Result<fs::DirEntry>>> {
    let listing = fs::read_dir(path).map(|entries| entries.collect::<Vec<_>>());
    let seen = listing
        .as_ref()
        .map_or(Seen::Absent, |entries| Seen::Hashed(listing_digest(entries)));
    record(Class::Dir, path, seen, Coverage::Unprobed);
    listing.map(Vec::into_iter)
}

fn listing_digest(entries: &[io::Result<fs::DirEntry>]) -> Hash {
    let mut names: Vec<(String, bool)> = entries
        .iter()
        .filter_map(|entry| entry.as_ref().ok())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.file_type().is_ok_and(|kind| kind.is_dir()),
            )
        })
        .collect();
    names.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    for (name, is_dir) in names {
        hasher.update(name.as_bytes());
        hasher.update(&[u8::from(is_dir), 0]);
    }
    let mut out = [0u8; HASH_LEN];
    out.copy_from_slice(&hasher.finalize().as_bytes()[..HASH_LEN]);
    out
}

/// The entries of a directory walk of `builder` rooted at `root`, recording the ignore files it
/// consults: `.gitignore` and `.ignore` of every directory it enters (present or not) and
/// `.git/info/exclude`. The global excludes file and the ignore files above `root` are turned off so
/// that nothing outside the recorded set can change which entries come back.
pub(crate) fn walk(mut builder: ignore::WalkBuilder, root: &Path) -> impl Iterator<Item = ignore::DirEntry> {
    builder.git_global(false).parents(false);
    note_ignore_file(&root.join(GIT_EXCLUDE));
    builder.build().filter_map(Result::ok).inspect(|entry| {
        if entry.file_type().is_some_and(|kind| kind.is_dir()) {
            for name in IGNORE_FILES {
                note_ignore_file(&entry.path().join(name));
            }
        }
    })
}

fn note_ignore_file(path: &Path) {
    // Whether a read fails is what is recorded, so the error itself is not needed.
    let _ = read(path, Coverage::Unprobed);
}

/// Every path a pass read, as the scan persists it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Recorded {
    entries: BTreeMap<Key, Observation>,
    overflow: bool,
}

impl Recorded {
    /// Whether the pass read more than the bounds allow, so nothing was kept.
    pub(crate) fn overflowed(&self) -> bool {
        self.overflow
    }

    /// The record a pass that overflowed the bounds leaves: nothing kept, the overflow noted.
    pub(crate) fn overflowed_marker() -> Self {
        Self {
            entries: BTreeMap::new(),
            overflow: true,
        }
    }

    /// The observation of the file at repo-relative `rel`.
    pub(crate) fn file(&self, rel: &str) -> Option<Observation> {
        self.entries.get(&(Class::File, rel.to_owned())).copied()
    }

    /// Whether any recorded path now differs from what the pass saw.
    pub(crate) fn differs(&self, root: &Path) -> bool {
        let entries: Vec<(&Key, &Observation)> = self.entries.iter().collect();
        entries
            .par_iter()
            .any(|((class, key), observation)| !still_holds(root, *class, key, observation.seen))
    }

    /// Add what a later pass saw that this set lacks, and take the later pass's word for the
    /// paths in `refresh` that were recorded as probed. Everything else keeps its recorded
    /// observation, so a path that changed under a pass that did not account for it still differs.
    pub(crate) fn absorb(&mut self, later: Recorded, refresh: &[String]) {
        self.overflow |= later.overflow;
        for ((class, key), observation) in later.entries {
            let slot = (class, key);
            match self.entries.get(&slot) {
                None => {
                    self.entries.insert(slot, observation);
                }
                Some(known) if known.probed && class == Class::File && refresh.contains(&slot.1) => {
                    self.entries.insert(slot, observation);
                }
                Some(_) => {}
            }
        }
        self.enforce_bounds();
    }

    fn enforce_bounds(&mut self) {
        let probes = self
            .entries
            .iter()
            .filter(|((class, _), obs)| counts_as_probe(*class, obs.seen))
            .count();
        if probes > MAX_RECORDED_PROBES || self.entries.len() - probes > MAX_RECORDED_READS {
            self.overflow = true;
        }
        if self.overflow {
            self.entries.clear();
        }
    }

    /// Encode as `overflow, count, then per entry: class, probed, seen, [hash], key length, key`.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.overflow));
        out.extend_from_slice(&u32::try_from(self.entries.len()).unwrap_or(u32::MAX).to_be_bytes());
        for ((class, key), observation) in &self.entries {
            out.extend_from_slice(&[class.tag(), u8::from(observation.probed), observation.seen.tag()]);
            if let Seen::Hashed(hash) = observation.seen {
                out.extend_from_slice(&hash);
            }
            out.extend_from_slice(&u32::try_from(key.len()).unwrap_or(u32::MAX).to_be_bytes());
            out.extend_from_slice(key.as_bytes());
        }
    }

    /// The inverse of [`Self::encode`], reading from `cursor`; `None` for a malformed record.
    pub(crate) fn decode(cursor: &mut Cursor<'_>) -> Option<Self> {
        let overflow = cursor.byte()? != 0;
        let count = cursor.u32()?;
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            let class = Class::from_tag(cursor.byte()?)?;
            let probed = cursor.byte()? != 0;
            let seen = match cursor.byte()? {
                0 => Seen::Absent,
                1 => Seen::Present,
                2 => Seen::Hashed(cursor.hash()?),
                3 => Seen::Unstable,
                _ => return None,
            };
            let key = cursor.string()?;
            entries.insert((class, key), Observation { seen, probed });
        }
        Some(Self { entries, overflow })
    }
}

/// A read position in an encoded record.
pub(crate) struct Cursor<'a> {
    bytes: &'a [u8],
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.bytes.split_at_checked(len)?;
        self.bytes = tail;
        Some(head)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        self.take(4)?.try_into().ok().map(u32::from_be_bytes)
    }

    pub(crate) fn hash(&mut self) -> Option<Hash> {
        self.take(HASH_LEN)?.try_into().ok()
    }

    pub(crate) fn string(&mut self) -> Option<String> {
        let len = usize::try_from(self.u32()?).ok()?;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    /// Whether every byte was consumed.
    pub(crate) fn finished(&self) -> bool {
        self.bytes.is_empty()
    }
}

fn path_of(root: &Path, key: &str) -> PathBuf {
    key.strip_prefix(ABSOLUTE_MARK)
        .map_or_else(|| root.join(key), PathBuf::from)
}

/// Whether the path `key` still shows what was recorded.
fn still_holds(root: &Path, class: Class, key: &str, seen: Seen) -> bool {
    let path = path_of(root, key);
    match (class, seen) {
        (_, Seen::Unstable) => false,
        (Class::File, Seen::Absent) => !path.is_file(),
        (Class::File, Seen::Present) => path.is_file(),
        (Class::File, Seen::Hashed(hash)) => fs::read(&path).is_ok_and(|bytes| digest(&bytes) == hash),
        (Class::Dir, Seen::Absent) => fs::read_dir(&path).is_err(),
        (Class::Dir, Seen::Hashed(hash)) => {
            fs::read_dir(&path).is_ok_and(|entries| listing_digest(&entries.collect::<Vec<_>>()) == hash)
        }
        (Class::Canon, Seen::Absent) => fs::canonicalize(&path).is_err(),
        (Class::Canon, Seen::Hashed(hash)) => {
            fs::canonicalize(&path).is_ok_and(|target| digest(target.to_string_lossy().as_bytes()) == hash)
        }
        (Class::Link, Seen::Absent) => fs::read_link(&path).is_err(),
        (Class::Link, Seen::Hashed(hash)) => {
            fs::read_link(&path).is_ok_and(|target| digest(target.to_string_lossy().as_bytes()) == hash)
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "resolver_io_tests.rs"]
mod tests;
