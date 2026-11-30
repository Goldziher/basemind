//! When a working-tree scan may re-stitch only what it changed.
//!
//! The wholesale resolve pass ([`resolve_pass`]) restages every indexed file and re-stitches every
//! importer; on a large repository that is minutes of work for a rescan in which nothing moved. The
//! scoped pass ([`resolve_pass_incremental`]) is exact when four things hold, and this module is
//! where a scan checks them and falls back to the wholesale pass when one does not:
//!
//! 1. **The probe rows cover every importer** (the `import_probe_ver` stamp), so the reverse-import
//!    lookup finds every importer a changed path can affect.
//! 2. **The previous pass ran to completion and nothing was indexed since** (the dirty mark of
//!    `index::resolve_stamp` is clear): no file's entry moved without its facts following.
//! 3. **The pass ran under the same resolver**: the same [`RESOLVE_EPOCH`], build features and
//!    `precise_resolution` setting. A different one means every file's facts are stale.
//! 4. **No resolver-config file changed.** The probe index stores hashes, so it cannot list the
//!    non-indexed files a resolver read; instead each completed pass records a digest over the
//!    path, size and modification time of every candidate whose name a resolver reads
//!    ([`is_resolver_config`]), and a scan recomputes it from its own candidate walk. An added,
//!    removed or touched config file changes the digest.
//!
//! On top of that, a first scan and a scan that changed more than
//! [`INCREMENTAL_MAX_CHANGED_PERCENT`] of the indexed files run wholesale (the scoped pass stops
//! paying), and a scan that changed nothing at all skips the pass.
//!
//! The changed and removed sets come from comparing the file map before the drive with the file map
//! after it ([`IndexedSnapshot`]), not from per-file statuses, so every route by which an entry can
//! move is covered.

use std::path::Path;

use ahash::AHashMap;

use crate::config::MaxFootprint;
use crate::config::list_only::ListedEntry;
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
use crate::index::view::IndexView;
use crate::intel::model::RESOLVE_EPOCH;
use crate::intel::resolve_pass::{PathDelta, resolve_pass, resolve_pass_incremental};
use crate::path::RelPath;
use crate::store::Store;

/// Share of the indexed files, in percent, above which a scan changed too much for the scoped pass
/// to pay for itself and runs the wholesale one.
pub(crate) const INCREMENTAL_MAX_CHANGED_PERCENT: usize = 25;

/// Layout revision of the encoded [`ResolveState`]; a record of another revision never matches.
const STATE_VERSION: u8 = 1;

/// Encoded length of a [`ResolveState`]: version, epoch (2), build, precision, config digest (32).
const STATE_LEN: usize = 1 + 2 + 1 + 1 + 32;

/// Files a resolver reads besides the sources it indexes: manifests, workspace declarations and
/// compiler configs (`resolver_js_workspace`, `resolver_python`, `resolver::java`,
/// `module_rust_crates`, `module_go`). `tsconfig*.json` and `jsconfig*.json` are matched by prefix
/// in [`is_resolver_config`] because a config may `extends` a sibling of another name.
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

/// Digest over the path, size and modification time of every resolver-config file among the scan's
/// candidates and list-only files, scoped to `scope` (the view). Computed from the candidate walk:
/// the tree is not walked again, and only the few config files are stat'ed. A candidate that cannot
/// be stat'ed contributes a marker no existing file can produce.
pub(crate) fn config_digest(
    root: &Path,
    scope: &str,
    candidates: &[String],
    listed: &[(String, ListedEntry)],
) -> [u8; 32] {
    let mut entries: Vec<(&str, u64, i64)> = candidates
        .iter()
        .map(String::as_str)
        .filter(|rel| is_resolver_config(rel) && !Path::new(rel).is_absolute())
        .map(|rel| {
            let (size, mtime) = std::fs::metadata(root.join(rel))
                .map_or((u64::MAX, i64::MIN), |meta| {
                    (meta.len(), crate::scanner_file::mtime_nanos(&meta))
                });
            (rel, size, mtime)
        })
        .collect();
    entries.extend(
        listed
            .iter()
            .filter(|(rel, _)| is_resolver_config(rel))
            .map(|(rel, entry)| (rel.as_str(), entry.size_bytes, entry.mtime)),
    );
    entries.sort_unstable();
    entries.dedup();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"basemind-resolver-config-v1\0");
    hasher.update(scope.as_bytes());
    for (rel, size, mtime) in entries {
        hasher.update(&[0]);
        hasher.update(rel.as_bytes());
        hasher.update(&size.to_le_bytes());
        hasher.update(&mtime.to_le_bytes());
    }
    *hasher.finalize().as_bytes()
}

/// What a completed resolve pass ran under; the pass after it may go scoped only when it would run
/// under the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolveState {
    epoch: u16,
    build: u8,
    precise: bool,
    config: [u8; 32],
}

impl ResolveState {
    /// The state a pass run now, with `precise` and the config `digest`, would record.
    pub(crate) fn current(precise: bool, config: [u8; 32]) -> Self {
        let features = [
            cfg!(feature = "code-intel-js"),
            cfg!(feature = "code-intel-stack"),
            cfg!(feature = "code-intel-python"),
        ];
        let build = features
            .iter()
            .enumerate()
            .fold(0u8, |bits, (bit, on)| bits | (u8::from(*on) << bit));
        Self {
            epoch: RESOLVE_EPOCH,
            build,
            precise,
            config,
        }
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(STATE_LEN);
        bytes.push(STATE_VERSION);
        bytes.extend_from_slice(&self.epoch.to_be_bytes());
        bytes.push(self.build);
        bytes.push(u8::from(self.precise));
        bytes.extend_from_slice(&self.config);
        bytes
    }

    /// `None` for a record of another layout revision or a truncated one.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != STATE_LEN || bytes[0] != STATE_VERSION {
            return None;
        }
        Some(Self {
            epoch: u16::from_be_bytes([bytes[1], bytes[2]]),
            build: bytes[3],
            precise: bytes[4] != 0,
            config: bytes[5..].try_into().ok()?,
        })
    }
}

/// The indexed files as a scan found them before it ran: the path and a digest of what resolution
/// reads of the entry (content hash and language).
pub(crate) struct IndexedSnapshot(AHashMap<RelPath, [u8; 16]>);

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
        Self(
            store
                .index
                .files
                .iter()
                .map(|(rel, entry)| (rel.clone(), entry_digest(entry)))
                .collect(),
        )
    }

    /// Number of files indexed when the snapshot was taken.
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// How the file map now differs from the snapshot. Sorted.
    pub(crate) fn delta(&self, store: &Store) -> IndexDelta {
        let mut changed: Vec<String> = store
            .index
            .files
            .iter()
            .filter(|(rel, entry)| self.0.get(*rel) != Some(&entry_digest(entry)))
            .map(|(rel, _)| rel.to_str_lossy().into_owned())
            .collect();
        let mut removed: Vec<String> = self
            .0
            .keys()
            .filter(|rel| !store.index.files.contains_key(*rel))
            .map(|rel| rel.to_str_lossy().into_owned())
            .collect();
        changed.sort_unstable();
        removed.sort_unstable();
        IndexDelta { changed, removed }
    }
}

/// Why a scan ran the wholesale pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WholesaleReason {
    /// The probe rows do not cover every importer.
    ProbesIncomplete,
    /// A change to the indexed set was never followed by a completed pass.
    Interrupted,
    /// No completed pass recorded what it ran under.
    NoState,
    /// Nothing was indexed before this scan.
    FirstScan,
    /// `precise_resolution` differs from the last pass's.
    PreciseChanged,
    /// A resolver-config file was added, removed or touched.
    ConfigChanged,
    /// The resolver version or build differs from the last pass's.
    ResolverChanged,
    /// The scan changed more than [`INCREMENTAL_MAX_CHANGED_PERCENT`] of the indexed files.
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

/// Everything [`decide`] weighs.
pub(crate) struct ModeInputs<'a> {
    pub probes_complete: bool,
    pub dirty: bool,
    pub stored: Option<&'a [u8]>,
    pub current: &'a ResolveState,
    pub indexed_before: usize,
    pub delta: &'a IndexDelta,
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
    if stored.precise != current.precise {
        return wholesale(Why::PreciseChanged);
    }
    if stored.epoch != current.epoch || stored.build != current.build {
        return wholesale(Why::ResolverChanged);
    }
    if stored.config != current.config {
        return wholesale(Why::ConfigChanged);
    }
    let moved = inputs.delta.changed.len() + inputs.delta.removed.len();
    if moved == 0 {
        return ResolveMode::Skipped;
    }
    if moved * 100 > inputs.indexed_before * INCREMENTAL_MAX_CHANGED_PERCENT {
        return wholesale(Why::TooManyChanges);
    }
    ResolveMode::Incremental
}

/// Run the resolve phase of a working-tree scan in the mode [`decide`] picks, and record the state
/// it leaves when it completed. `before` is the file map as the scan found it and `config` the
/// [`config_digest`] of its candidate walk. Returns whether the pass completed, and the mode.
pub(crate) fn resolve_for_scan(
    root: &Path,
    store: &Store,
    precise: bool,
    footprint: MaxFootprint,
    before: &IndexedSnapshot,
    config: [u8; 32],
) -> (bool, ResolveMode) {
    let Some(index_db) = store.index_db.as_ref() else {
        return (true, ResolveMode::Skipped);
    };
    let delta = before.delta(store);
    let current = ResolveState::current(precise, config);
    let stored = index_db.resolve_state().ok().flatten();
    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    let probes_complete = index_db.view().import_probes_complete();
    #[cfg(not(any(feature = "code-intel-js", feature = "code-intel-stack")))]
    let probes_complete = true;
    let mode = decide(&ModeInputs {
        probes_complete,
        dirty: index_db.resolve_dirty(),
        stored: stored.as_deref(),
        current: &current,
        indexed_before: before.len(),
        delta: &delta,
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
    let complete = match mode {
        ResolveMode::Skipped => return (true, mode),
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
        ),
        ResolveMode::Wholesale(_) => resolve_pass(root, store, precise, footprint),
    };
    if complete {
        settle(index_db, &current);
    }
    (complete, mode)
}

/// Record `state` as what the completed pass ran under and clear the dirty mark. The state goes
/// first: a failure between the two leaves the mark set, which only costs a wholesale pass.
pub(crate) fn settle(index_db: &crate::index::IndexDb, state: &ResolveState) {
    let recorded = index_db
        .record_resolve_state(&state.encode())
        .and_then(|()| index_db.set_resolve_dirty(false));
    if let Err(error) = recorded {
        tracing::warn!(%error, "resolve pass: could not record the resolver state");
    }
}

/// Mark the resolve pass owed when the scan has moved the indexed set from `before`. Called before
/// the file map is made durable, so a scan that dies afterwards is noticed by the next one.
pub(crate) fn mark_owed_if_changed(store: &Store, before: &IndexedSnapshot) {
    let Some(index_db) = store.index_db.as_ref() else {
        return;
    };
    let delta = before.delta(store);
    if delta.changed.is_empty() && delta.removed.is_empty() {
        return;
    }
    if let Err(error) = index_db.set_resolve_dirty(true) {
        tracing::warn!(%error, "resolve pass: could not mark the pass owed");
    }
}

#[cfg(test)]
#[path = "resolve_state_tests.rs"]
mod tests;
