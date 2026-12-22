//! When a working-tree scan may re-stitch only what it changed.
//!
//! The wholesale resolve pass ([`resolve_pass`]) restages every indexed file and re-stitches every
//! importer; on a large repository that is minutes of work for a rescan in which nothing moved. The
//! scoped pass (`resolve_pass_incremental`) is exact when four things hold, and this module is
//! where a scan checks them and falls back to the wholesale pass when one does not:
//!
//! 1. **The probe rows cover every importer** (the `import_probe_ver` stamp), so the reverse-import
//!    lookup finds every importer a changed path can affect.
//! 2. **The previous pass ran to completion and nothing was indexed since** (the dirty mark of
//!    `index::resolve_stamp` is clear): no file's entry moved without its facts following. A mark
//!    that names the paths an unfinished pass owed (a watcher batch a client rescan preempted) does
//!    not force the wholesale pass: those paths join the scan's own change set instead.
//! 3. **The pass ran under the same resolver**: the same `RESOLVE_EPOCH`, build features and
//!    `precise_resolution` setting, for the same view and root. A different one means every file's
//!    facts are stale.
//! 4. **Nothing the resolvers read outside the index changed.** The probe index stores hashes, so
//!    it cannot list the non-indexed files a resolver read. Instead every completed pass records
//!    what it actually read (`resolver_io`): the content hash of each file read, whether each probed
//!    file exists, the listing of each directory it listed, the ignore files its directory walks
//!    consulted. A scan re-observes exactly those paths and any difference forces the wholesale
//!    pass (`inputs_changed`). Two cheaper guards sit beside it. The config files of the scan's
//!    candidate walk, chosen by name (`is_resolver_config`) and hashed by content, catch a
//!    manifest that appeared where no resolver had looked yet (`config_changed`). A pass that read
//!    more than `resolver_io` bounds records nothing and leaves the scan on the wholesale pass every
//!    time (`inputs_unbounded`).
//!
//! On top of that, a first scan and a scan that changed more than
//! `INCREMENTAL_MAX_CHANGED_PERCENT` of the indexed files (or more than `[scan]
//! incremental_resolve_max` files, when set) run wholesale (the scoped pass stops
//! paying), and a scan that changed nothing at all skips the pass.
//!
//! The changed and removed sets come from comparing the file map before the drive with the file map
//! after it (`IndexedSnapshot`), not from per-file statuses, so every route by which an entry can
//! move is covered.
//!
//! A scoped pass reads inputs too, so what it reads that the record lacks is added to the record
//! ([`resolver_io::Recorded::absorb`]); the entries already there keep what they recorded, so a file
//! that moved while the pass ran still differs at the next scan. The watcher's scoped pass keeps the
//! record in step the same way (`run_watcher_pass`) and re-baselines the inputs the batch changed
//! when a resolver recorded them as probes of the importers the pass re-stitched.
//!
//! Limits. A file's observation is its content hash, so the check is exact for what is read, but a
//! path that is only probed is compared by existence. The unchanged-file fast path of the scan still
//! compares size and modification time with nanosecond resolution, so an edit that keeps both
//! within the filesystem's timestamp granularity is as invisible to it as to any mtime-based tool.

use std::path::Path;

use ahash::{AHashMap, AHashSet};

use crate::config::list_only::ListedEntry;
use crate::config::{CodeIntelConfig, MaxFootprint};
use crate::index::resolve_stamp::ResolveOwed;
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
use crate::index::view::IndexView;
use crate::intel::model::RESOLVE_EPOCH;
use crate::intel::python_resolver;
use crate::intel::resolve_cache;
use crate::intel::resolve_pass::{PathDelta, apply_external_indexes, resolve_pass, resolve_pass_incremental};
use crate::intel::resolver_io::{self, Cursor, HASH_LEN, Hash, Recorded, Recording, Seen};
use crate::path::RelPath;
use crate::store::Store;

/// Share of the indexed files, in percent, above which a scan changed too much for the scoped pass
/// to pay for itself and runs the wholesale one.
pub(crate) const INCREMENTAL_MAX_CHANGED_PERCENT: usize = 25;

/// Layout revision of the encoded [`ResolveState`]; a record of another revision never matches.
const STATE_VERSION: u8 = 4;

/// Where the active Python resolver mode sits in the build word, above the seven feature bits.
const PYTHON_RESOLVER_SHIFT: u8 = 7;

/// Encoded length of a [`ResolveState`]: version, epoch (2), build (2), precision, rulesets stamp (4),
/// origin, inputs digest.
const STATE_LEN: usize = 1 + 2 + 2 + 1 + 4 + HASH_LEN + HASH_LEN;

/// Layout revision of the encoded [`Inputs`].
const INPUTS_VERSION: u8 = 1;

/// Files a resolver reads besides the sources it indexes: manifests, workspace declarations and
/// compiler configs (`resolver_js_workspace`, `resolver_python`, `resolver::java`,
/// `module_rust_crates`, `module_go`). `tsconfig*.json` and `jsconfig*.json` are matched by prefix
/// in `is_resolver_config` because a config may `extends` a sibling of another name.
const CONFIG_BASENAMES: &[&str] = &[
    "package.json",
    "pnpm-workspace.yaml",
    "Cargo.toml",
    "go.mod",
    "go.work",
    "pyproject.toml",
    "setup.cfg",
    "setup.py",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
];

/// Prefixes of the JS/TS compiler config names (`tsconfig.json`, `tsconfig.base.json`).
const CONFIG_JSON_PREFIXES: &[&str] = &["tsconfig", "jsconfig"];

/// Whether the repo-relative `rel` names a file a resolver reads as configuration.
pub(crate) fn is_resolver_config(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    CONFIG_BASENAMES.contains(&name)
        || (name.ends_with(".json") && CONFIG_JSON_PREFIXES.iter().any(|prefix| name.starts_with(prefix)))
}

/// The config files of a scan's candidate walk, by name, each with a hash of its content: the cheap
/// guard for a manifest no resolver has looked at yet. Sorted by path.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct NamedConfigs(Vec<(String, Hash)>);

impl NamedConfigs {
    fn set(&mut self, rel: &str, hash: Hash) {
        match self.0.binary_search_by(|(known, _)| known.as_str().cmp(rel)) {
            Ok(at) => self.0[at].1 = hash,
            Err(at) => self.0.insert(at, (rel.to_owned(), hash)),
        }
    }

    fn remove(&mut self, rel: &str) {
        self.0.retain(|(known, _)| known != rel);
    }
}

/// The named config files among the scan's candidates and list-only files. Computed from the
/// candidate walk: the tree is not walked again, and only the few config files are read. A
/// candidate that cannot be read contributes a marker no content produces; a list-only file, which
/// the scan never reads, contributes its size and modification time.
pub(crate) fn named_configs(root: &Path, candidates: &[String], listed: &[(String, ListedEntry)]) -> NamedConfigs {
    let mut entries: std::collections::BTreeMap<&str, Hash> = candidates
        .iter()
        .map(String::as_str)
        .filter(|rel| is_resolver_config(rel) && !Path::new(rel).is_absolute())
        .map(|rel| {
            let hash = std::fs::read(root.join(rel)).map_or_else(
                |_| resolver_io::digest(b"unreadable"),
                |bytes| resolver_io::digest(&bytes),
            );
            (rel, hash)
        })
        .collect();
    for (rel, entry) in listed.iter().filter(|(rel, _)| is_resolver_config(rel)) {
        let mut marker = b"listed".to_vec();
        marker.extend_from_slice(&entry.size_bytes.to_le_bytes());
        marker.extend_from_slice(&entry.mtime.to_le_bytes());
        entries
            .entry(rel.as_str())
            .or_insert_with(|| resolver_io::digest(&marker));
    }
    NamedConfigs(entries.into_iter().map(|(rel, hash)| (rel.to_owned(), hash)).collect())
}

/// What a completed resolve pass read: the named config files and every path a resolver observed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Inputs {
    named: NamedConfigs,
    reads: Recorded,
}

impl Inputs {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![INPUTS_VERSION];
        bytes.extend_from_slice(&u32::try_from(self.named.0.len()).unwrap_or(u32::MAX).to_be_bytes());
        for (rel, hash) in &self.named.0 {
            bytes.extend_from_slice(&u32::try_from(rel.len()).unwrap_or(u32::MAX).to_be_bytes());
            bytes.extend_from_slice(rel.as_bytes());
            bytes.extend_from_slice(hash);
        }
        self.reads.encode(&mut bytes);
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let (version, rest) = bytes.split_first()?;
        if *version != INPUTS_VERSION {
            return None;
        }
        let mut cursor = Cursor::new(rest);
        let count = cursor.u32()?;
        let mut named = Vec::new();
        for _ in 0..count {
            named.push((cursor.string()?, cursor.hash()?));
        }
        let reads = Recorded::decode(&mut cursor)?;
        cursor.finished().then_some(Self {
            named: NamedConfigs(named),
            reads,
        })
    }
}

/// What a completed pass ran under; the pass after it may go scoped only when it would run under
/// the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolveState {
    epoch: u16,
    build: u16,
    precise: bool,
    /// The stamp over every stack-graph ruleset the pass ran with.
    rulesets: u32,
    /// The view and root the pass ran for.
    origin: Hash,
    /// Digest of the encoded [`Inputs`] row that goes with this record.
    inputs: Hash,
}

impl ResolveState {
    /// The state a pass run now, for `origin` and with `precise`, would record.
    pub(crate) fn current(precise: bool, origin: Hash) -> Self {
        let features = [
            cfg!(feature = "code-intel-js"),
            cfg!(feature = "code-intel-stack"),
            cfg!(feature = "code-intel-python"),
            cfg!(feature = "code-intel-php"),
            cfg!(feature = "code-intel-ty"),
            cfg!(feature = "code-intel-solidity"),
            cfg!(feature = "code-intel-lua"),
        ];
        let build = features
            .iter()
            .enumerate()
            .fold(0u16, |bits, (bit, on)| bits | (u16::from(*on) << bit));
        let build = build | (u16::from(python_resolver::state_code()) << PYTHON_RESOLVER_SHIFT);
        Self {
            epoch: RESOLVE_EPOCH,
            build,
            precise,
            rulesets: resolve_cache::rulesets_stamp(),
            origin,
            inputs: [0; HASH_LEN],
        }
    }

    /// The same state vouching for the inputs row `bytes`.
    fn vouching_for(&self, bytes: &[u8]) -> Self {
        Self {
            inputs: resolver_io::digest(bytes),
            ..self.clone()
        }
    }

    /// Whether both ran under the same resolver for the same view and root, whatever they read.
    fn same_run(&self, other: &Self) -> bool {
        (self.epoch, self.build, self.precise, self.rulesets, self.origin)
            == (other.epoch, other.build, other.precise, other.rulesets, other.origin)
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(STATE_LEN);
        bytes.push(STATE_VERSION);
        bytes.extend_from_slice(&self.epoch.to_be_bytes());
        bytes.extend_from_slice(&self.build.to_be_bytes());
        bytes.push(u8::from(self.precise));
        bytes.extend_from_slice(&self.rulesets.to_be_bytes());
        bytes.extend_from_slice(&self.origin);
        bytes.extend_from_slice(&self.inputs);
        bytes
    }

    /// `None` for a record of another layout revision or a truncated one.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != STATE_LEN || bytes[0] != STATE_VERSION {
            return None;
        }
        let origin_start = 10;
        let origin_end = origin_start + HASH_LEN;
        Some(Self {
            epoch: u16::from_be_bytes([bytes[1], bytes[2]]),
            build: u16::from_be_bytes([bytes[3], bytes[4]]),
            precise: bytes[5] != 0,
            rulesets: u32::from_be_bytes(bytes[6..origin_start].try_into().ok()?),
            origin: bytes[origin_start..origin_end].try_into().ok()?,
            inputs: bytes[origin_end..].try_into().ok()?,
        })
    }
}

/// The view and root a pass runs for: a record written for another one never matches.
pub(crate) fn origin(view: &str, root: &Path) -> Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"basemind-resolve-origin-v1\0");
    hasher.update(view.as_bytes());
    hasher.update(&[0]);
    hasher.update(root.to_string_lossy().as_bytes());
    let mut out = [0u8; HASH_LEN];
    out.copy_from_slice(&hasher.finalize().as_bytes()[..HASH_LEN]);
    out
}

/// The indexed files as a scan found them before it ran: the path and a digest of what resolution
/// reads of the entry (content hash and language).
pub(crate) struct IndexedSnapshot {
    files: AHashMap<RelPath, [u8; 16]>,
    /// What an earlier pass still owed when the snapshot was taken. The scan marks its own change
    /// owed before it decides the mode, so only the mark as it stood before the scan moved anything
    /// says an earlier scan was interrupted.
    owed: ResolveOwed,
}

/// What a scan did to the indexed set, repo-relative.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct IndexDelta {
    /// Added, or whose content hash or language moved.
    pub changed: Vec<String>,
    /// No longer indexed.
    pub removed: Vec<String>,
}

fn entry_digest(entry: &crate::store::FileEntry) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(entry.hash_hex.as_bytes());
    hasher.update(&[0]);
    hasher.update(entry.language.as_bytes());
    let mut digest = [0u8; 16];
    digest.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    digest
}

impl IndexedSnapshot {
    /// The file map as it stands.
    pub(crate) fn capture(store: &Store) -> Self {
        Self {
            files: store
                .index
                .files
                .iter()
                .map(|(rel, entry)| (rel.clone(), entry_digest(entry)))
                .collect(),
            owed: store
                .index_db
                .as_ref()
                .map_or(ResolveOwed::Nothing, |db| db.resolve_owed()),
        }
    }

    /// Number of files indexed when the snapshot was taken.
    pub(crate) fn len(&self) -> usize {
        self.files.len()
    }

    /// How the file map now differs from the snapshot. Sorted.
    pub(crate) fn delta(&self, store: &Store) -> IndexDelta {
        let mut changed: Vec<String> = store
            .index
            .files
            .iter()
            .filter(|(rel, entry)| self.files.get(*rel) != Some(&entry_digest(entry)))
            .map(|(rel, _)| rel.to_str_lossy().into_owned())
            .collect();
        let mut removed: Vec<String> = self
            .files
            .keys()
            .filter(|rel| !store.index.files.contains_key(*rel))
            .map(|rel| rel.to_str_lossy().into_owned())
            .collect();
        changed.sort_unstable();
        removed.sort_unstable();
        IndexDelta { changed, removed }
    }

    /// [`delta`](Self::delta) with the paths an earlier, unfinished pass owed folded in: an owed
    /// path still indexed counts as changed, one no longer indexed as removed. The flag says an
    /// owed change of unknown extent remains, which only the wholesale pass covers.
    pub(crate) fn owed_delta(&self, store: &Store) -> (IndexDelta, bool) {
        let mut delta = self.delta(store);
        let paths = match &self.owed {
            ResolveOwed::Nothing => return (delta, false),
            ResolveOwed::Unknown => return (delta, true),
            ResolveOwed::Paths(paths) => paths,
        };
        for rel in paths {
            let side = if store.lookup(rel).is_some() {
                &mut delta.changed
            } else {
                &mut delta.removed
            };
            side.push(rel.clone());
        }
        for side in [&mut delta.changed, &mut delta.removed] {
            side.sort_unstable();
            side.dedup();
        }
        (delta, false)
    }
}

/// Why a scan ran the wholesale pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WholesaleReason {
    /// The probe rows do not cover every importer.
    ProbesIncomplete,
    /// A change to the indexed set of unknown extent was never followed by a completed pass.
    Interrupted,
    /// No completed pass recorded what it ran under, or its record is for another view or root.
    NoState,
    /// Nothing was indexed before this scan.
    FirstScan,
    /// `precise_resolution` differs from the last pass's.
    PreciseChanged,
    /// A config file named like a resolver manifest was added, removed or edited.
    ConfigChanged,
    /// A path a resolver read last time (a config, a probed file, a listing, an ignore file) now
    /// differs.
    InputsChanged,
    /// The last pass read more than the record can hold, so the inputs cannot be checked.
    InputsUnbounded,
    /// The resolver version or build differs from the last pass's.
    ResolverChanged,
    /// The scan changed more than `INCREMENTAL_MAX_CHANGED_PERCENT` of the indexed files.
    TooManyChanges,
}

impl WholesaleReason {
    /// The stable name logged and reported.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProbesIncomplete => "probes_incomplete",
            Self::Interrupted => "interrupted",
            Self::NoState => "no_state",
            Self::FirstScan => "first_scan",
            Self::PreciseChanged => "precise_changed",
            Self::ConfigChanged => "config_changed",
            Self::InputsChanged => "inputs_changed",
            Self::InputsUnbounded => "inputs_unbounded",
            Self::ResolverChanged => "resolver_changed",
            Self::TooManyChanges => "too_many_changes",
        }
    }
}

/// How a scan's resolve phase ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    /// Nothing changed under the recorded state: no pass ran.
    Skipped,
    /// Only the changed files and their importers were re-resolved.
    Incremental,
    /// Every file was re-resolved.
    Wholesale(WholesaleReason),
}

impl ResolveMode {
    /// `skipped`, `incremental` or `wholesale`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skipped => "skipped",
            Self::Incremental => "incremental",
            Self::Wholesale(_) => "wholesale",
        }
    }
}

/// What re-checking the recorded inputs found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputsVerdict {
    /// The inputs row is missing, torn or unreadable.
    Missing,
    /// The last pass overflowed the record.
    Unbounded,
    /// A named config file differs.
    NamedChanged,
    /// A recorded path differs.
    ReadsChanged,
    /// Everything recorded still holds.
    Unchanged,
}

/// Re-check the recorded `stored` inputs against the tree under `root` and the scan's `named`
/// configs.
fn verdict(root: &Path, stored: Option<&Inputs>, named: &NamedConfigs) -> InputsVerdict {
    let Some(stored) = stored else {
        return InputsVerdict::Missing;
    };
    if stored.reads.overflowed() {
        InputsVerdict::Unbounded
    } else if stored.named != *named {
        InputsVerdict::NamedChanged
    } else if stored.reads.differs(root) {
        InputsVerdict::ReadsChanged
    } else {
        InputsVerdict::Unchanged
    }
}

/// Everything [`decide`] weighs. `inputs` is called at most once, and only when the cheaper checks
/// pass: re-observing the recorded inputs reads files.
pub(crate) struct ModeInputs<'a> {
    pub probes_complete: bool,
    pub dirty: bool,
    pub stored: Option<&'a [u8]>,
    pub current: &'a ResolveState,
    pub inputs: &'a dyn Fn() -> InputsVerdict,
    pub indexed_before: usize,
    pub delta: &'a IndexDelta,
    /// `[scan] incremental_resolve_max`: the most moved files the scoped pass takes; `0` keeps the
    /// proportional `INCREMENTAL_MAX_CHANGED_PERCENT` bound.
    pub max_moved: usize,
}

/// The cheapest pass that is exactly as good as the wholesale one, with the reason when it is that.
pub(crate) fn decide(inputs: &ModeInputs<'_>) -> ResolveMode {
    use WholesaleReason as Why;
    let wholesale = ResolveMode::Wholesale;
    if inputs.indexed_before == 0 {
        return wholesale(Why::FirstScan);
    }
    if !inputs.probes_complete {
        return wholesale(Why::ProbesIncomplete);
    }
    if inputs.dirty {
        return wholesale(Why::Interrupted);
    }
    let Some(stored) = inputs.stored else {
        return wholesale(Why::NoState);
    };
    let Some(stored) = ResolveState::decode(stored) else {
        return wholesale(Why::ResolverChanged);
    };
    let current = inputs.current;
    if stored.origin != current.origin {
        return wholesale(Why::NoState);
    }
    if stored.precise != current.precise {
        return wholesale(Why::PreciseChanged);
    }
    if stored.epoch != current.epoch || stored.build != current.build || stored.rulesets != current.rulesets {
        return wholesale(Why::ResolverChanged);
    }
    match (inputs.inputs)() {
        InputsVerdict::Missing => return wholesale(Why::NoState),
        InputsVerdict::Unbounded => return wholesale(Why::InputsUnbounded),
        InputsVerdict::NamedChanged => return wholesale(Why::ConfigChanged),
        InputsVerdict::ReadsChanged => return wholesale(Why::InputsChanged),
        InputsVerdict::Unchanged => {}
    }
    let moved = inputs.delta.changed.len() + inputs.delta.removed.len();
    if moved == 0 {
        return ResolveMode::Skipped;
    }
    if exceeds_bound(moved, inputs.indexed_before, inputs.max_moved) {
        return wholesale(Why::TooManyChanges);
    }
    ResolveMode::Incremental
}

/// Whether `moved` files is more than the scoped pass takes: `max_moved` when the config sets one,
/// else `INCREMENTAL_MAX_CHANGED_PERCENT` of the `indexed_before` files.
fn exceeds_bound(moved: usize, indexed_before: usize, max_moved: usize) -> bool {
    if max_moved > 0 {
        moved > max_moved
    } else {
        moved * 100 > indexed_before * INCREMENTAL_MAX_CHANGED_PERCENT
    }
}

/// The recorded record, when it is whole: the state and the inputs it vouches for.
fn load(index_db: &crate::index::IndexDb) -> Option<(ResolveState, Inputs)> {
    let state = ResolveState::decode(&index_db.resolve_state().ok()??)?;
    let bytes = index_db.resolve_inputs().ok()??;
    (resolver_io::digest(&bytes) == state.inputs).then_some(())?;
    let inputs = Inputs::decode(&bytes)?;
    Some((state, inputs))
}

/// The repo-relative paths of the indexed files, for [`Recording::begin`].
fn indexed_paths(store: &Store) -> AHashSet<String> {
    store
        .index
        .files
        .keys()
        .map(|rel| rel.to_str_lossy().into_owned())
        .collect()
}

/// Run the resolve phase of a working-tree scan in the mode [`decide`] picks, and record the state
/// it leaves when it completed. `before` is the file map as the scan found it and `named` the
/// [`named_configs`] of its candidate walk; `max_moved` is `[scan] incremental_resolve_max`. Returns whether the pass completed, and the mode.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_for_scan(
    root: &Path,
    store: &Store,
    precise: bool,
    footprint: MaxFootprint,
    intel: &CodeIntelConfig,
    before: &IndexedSnapshot,
    named: NamedConfigs,
    max_moved: usize,
    events: &crate::events::Sink,
    cancel: &crate::scanner::ScanCancel,
) -> (bool, ResolveMode) {
    let Some(index_db) = store.index_db.as_ref() else {
        return (true, ResolveMode::Skipped);
    };
    let (delta, dirty) = before.owed_delta(store);
    let current = ResolveState::current(precise, origin(&store.view, root));
    let stored = index_db.resolve_state().ok().flatten();
    let recorded = load(index_db);
    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    let probes_complete = index_db.view().import_probes_complete();
    #[cfg(not(any(feature = "code-intel-js", feature = "code-intel-stack")))]
    let probes_complete = true;
    let mode = decide(&ModeInputs {
        probes_complete,
        dirty,
        stored: stored.as_deref(),
        current: &current,
        inputs: &|| verdict(root, recorded.as_ref().map(|(_, inputs)| inputs), &named),
        indexed_before: before.len(),
        delta: &delta,
        max_moved,
    });
    match mode {
        ResolveMode::Wholesale(reason) => {
            tracing::debug!(mode = mode.as_str(), reason = reason.as_str(), "resolve pass: mode");
        }
        _ => tracing::debug!(
            mode = mode.as_str(),
            changed = delta.changed.len(),
            removed = delta.removed.len(),
            "resolve pass: mode"
        ),
    }
    if mode == ResolveMode::Skipped {
        // Nothing changed under the recorded state, but an index rebuilt since the last scan still has to
        // be read, and the stage leaves the index as it is when the edges it computes are the ones there.
        let applied = apply_external_indexes(root, store, precise, footprint, intel, events, cancel, true);
        return (applied, mode);
    }
    let recording = Recording::begin(root, {
        let indexed = indexed_paths(store);
        move |rel| indexed.contains(rel)
    });
    let complete = match mode {
        ResolveMode::Incremental => resolve_pass_incremental(
            root,
            store,
            &PathDelta {
                changed: &delta.changed,
                removed: &delta.removed,
                other: &[],
            },
            precise,
            footprint,
            intel,
            events,
            cancel,
        ),
        _ => resolve_pass(root, store, precise, footprint, intel, events, cancel),
    };
    let complete = complete && apply_external_indexes(root, store, precise, footprint, intel, events, cancel, false);
    let observed = recording.finish();
    if complete {
        let reads = match (mode, recorded) {
            (ResolveMode::Incremental, Some((_, mut inputs))) => {
                inputs.reads.absorb(observed, &[]);
                inputs.reads
            }
            _ => observed,
        };
        settle(index_db, &current, &Inputs { named, reads });
    }
    (complete, mode)
}

/// Record `state` as what the completed pass ran under, with the `inputs` it read, and clear the
/// dirty mark. The state goes first: a failure between the two leaves the mark set, which only
/// costs a wholesale pass.
fn settle(index_db: &crate::index::IndexDb, state: &ResolveState, inputs: &Inputs) {
    let inputs = inputs.encode();
    let recorded = index_db
        .record_resolve_state(&state.vouching_for(&inputs).encode(), &inputs)
        .and_then(|()| index_db.set_resolve_dirty(false));
    if let Err(error) = recorded {
        tracing::warn!(%error, "resolve pass: could not record the resolver state");
    }
}

/// Run the watcher's scoped pass `pass`, recording what it reads, and keep the recorded state in
/// step with it. `covered` are the repo-relative paths the batch changed, removed or found probed:
/// the paths `pass` accounts for. Returns whether the pass completed.
///
/// What the pass read that the record lacks is added to it. A recorded input the batch changed is
/// re-baselined only when a resolver recorded it as a probe of the importers (those the pass
/// re-stitched); anything else that moved keeps its old observation, so the next scan sees it and
/// runs the wholesale pass. `owed` says an earlier pass is still owed: the record then describes an
/// older tree and is left alone.
pub(crate) fn run_watcher_pass(
    root: &Path,
    store: &Store,
    precise: bool,
    covered: &[String],
    owed: bool,
    pass: impl FnOnce() -> bool,
) -> bool {
    let Some(index_db) = store.index_db.as_ref() else {
        return pass();
    };
    let indexed = indexed_paths(store);
    let recording = Recording::begin(root, move |rel| indexed.contains(rel));
    let complete = pass();
    let observed = recording.finish();
    if !complete || owed {
        return complete;
    }
    let Some((state, mut inputs)) = load(index_db) else {
        return complete;
    };
    let current = ResolveState::current(precise, origin(&store.view, root));
    if !state.same_run(&current) {
        return complete;
    }
    let before = inputs.clone();
    let rebaselined: Vec<String> = covered
        .iter()
        .filter(|rel| inputs.reads.file(rel).is_some_and(|seen| seen.probed))
        .cloned()
        .collect();
    for rel in rebaselined.iter().filter(|rel| is_resolver_config(rel)) {
        match observed.file(rel).map(|seen| seen.seen) {
            Some(Seen::Hashed(hash)) => inputs.named.set(rel, hash),
            Some(Seen::Absent) => inputs.named.remove(rel),
            _ => {}
        }
    }
    inputs.reads.absorb(observed, &rebaselined);
    if inputs != before {
        settle_inputs(index_db, &state, &inputs);
    }
    complete
}

/// Replace the recorded inputs, leaving the dirty mark as it is.
fn settle_inputs(index_db: &crate::index::IndexDb, state: &ResolveState, inputs: &Inputs) {
    let inputs = inputs.encode();
    if let Err(error) = index_db.record_resolve_state(&state.vouching_for(&inputs).encode(), &inputs) {
        tracing::warn!(%error, "resolve pass: could not refresh the recorded inputs");
    }
}

/// Rewrite the recorded inputs as a pass that read more than the record can hold would leave them,
/// so the next scan reports `inputs_unbounded`. For tests of that fallback; a record that is not
/// whole is left as it is.
#[doc(hidden)]
pub fn mark_inputs_unbounded(index_db: &crate::index::IndexDb) {
    if let Some((state, mut inputs)) = load(index_db) {
        inputs.reads = Recorded::overflowed_marker();
        settle_inputs(index_db, &state, &inputs);
    }
}

/// Mark the resolve pass owed for the paths the scan has moved from `before`. Called before the file
/// map is made durable, so a scan that dies afterwards is noticed by the next one, which re-resolves
/// those paths.
pub(crate) fn mark_owed_if_changed(store: &Store, before: &IndexedSnapshot) {
    let Some(index_db) = store.index_db.as_ref() else {
        return;
    };
    let delta = before.delta(store);
    if delta.changed.is_empty() && delta.removed.is_empty() {
        return;
    }
    let moved = delta.changed.iter().chain(&delta.removed).map(String::as_str);
    if let Err(error) = index_db.owe_resolve_paths(moved) {
        tracing::warn!(%error, "resolve pass: could not mark the pass owed");
    }
}

#[cfg(test)]
#[path = "resolve_state_tests.rs"]
mod tests;
