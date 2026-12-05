//! Whole-component cleanup + introspection for the `.basemind/` cache — the CLI / MCP admin
//! surface ([`clear_component`], [`clear_single_view`], [`cache_stats`]) and the `du`-accurate
//! on-disk sizing it reports with.
//!
//! This is the second of the two responsibilities `store_gc.rs` used to carry (the first being
//! mark-and-sweep blob GC). Carved out because that file was over the 1000-line module cap and the
//! seam is real: nothing here reference-counts or reclaims a blob — it clears a named component
//! wholesale, or it only *measures*. It changes when the cache gains a component or a size field;
//! the sweep changes when the liveness rules change. `store_gc.rs` re-exports every public item, so
//! callers keep importing them from `crate::store_gc`.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::hashing;
use crate::store::{VIEWS_DIR, read_index, wipe_blobs_in};
use crate::store_blob_backend::{BlobItem, BlobStore, BlobStrayKind, BlobTier, FsBlobStore};
use crate::store_gc::{GcError, blob_stem, collect_referenced_hashes, read_dir};
use crate::store_gc_namespaces::namespace_schema;

/// Where the machine-global blob store and the record of its last sweep are.
#[derive(Debug, Clone)]
pub struct BlobStorePaths {
    /// `cache/blobs/`: one namespace directory per blob schema, and the un-namespaced blob files
    /// of builds from before the namespaces.
    pub root: PathBuf,
    /// The blob schema this binary reads and writes; its namespace is `root/v<schema>`.
    pub schema: u16,
    /// `cache/gc-state.json`, written by [`crate::store_gc_budget::persist_gc_state`].
    pub gc_state: PathBuf,
    /// `cache/repos/`: one directory per repository group, reported by [`cache_stats`] and never
    /// collected.
    pub repos: PathBuf,
}

impl BlobStorePaths {
    /// The machine-global store.
    pub(crate) fn global(data: &crate::data_root::DataRoot) -> Self {
        Self {
            root: data.global_blobs_root(),
            schema: crate::extract::SCHEMA_VER,
            gc_state: crate::store_gc_budget::gc_state_path(data),
            repos: data.cache_dir().join(crate::store::REPOS_DIR),
        }
    }

    /// The namespace this binary reads and writes.
    pub(crate) fn current(&self) -> PathBuf {
        self.root.join(format!("v{}", self.schema))
    }
}

/// Telemetry sink filename under `.basemind/`. Mirrors
/// [`crate::engine::telemetry::TELEMETRY_FILENAME`]; duplicated here to avoid a dependency on
/// the MCP module from the cleanup layer.
pub(crate) const TELEMETRY_FILENAME: &str = "telemetry.jsonl";
/// The generation of the telemetry log kept after a rotation (at 8 MiB, `TELEMETRY_ROTATE_BYTES` in
/// the MCP telemetry module).
pub(crate) const TELEMETRY_ROTATED_FILENAME: &str = "telemetry.jsonl.1";

/// A clearable component of the `.basemind/` cache directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheComponent {
    /// Content-addressed extraction blobs under `blobs/`.
    Blobs,
    /// Per-view `index.msgpack` + Fjall index trees under `views/`.
    Views,
    /// LanceDB vector store under `lance/` (intelligence builds only).
    Lance,
    /// `gix`-backed history/blame cache under `git-cache/`.
    GitCache,
    /// MCP per-call telemetry log (`telemetry.jsonl`).
    Telemetry,
    /// Everything: the whole `.basemind/` directory.
    All,
}

impl CacheComponent {
    /// The canonical lowercase token for this component, matching its [`std::str::FromStr`].
    pub fn as_str(self) -> &'static str {
        match self {
            CacheComponent::Blobs => "blobs",
            CacheComponent::Views => "views",
            CacheComponent::Lance => "lance",
            CacheComponent::GitCache => "git-cache",
            CacheComponent::Telemetry => "telemetry",
            CacheComponent::All => "all",
        }
    }
}

impl std::str::FromStr for CacheComponent {
    type Err = String;

    /// Parse a component token. Accepts `blobs|views|lance|git-cache|telemetry|all`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "blobs" => Ok(CacheComponent::Blobs),
            "views" => Ok(CacheComponent::Views),
            "lance" => Ok(CacheComponent::Lance),
            "git-cache" => Ok(CacheComponent::GitCache),
            "telemetry" => Ok(CacheComponent::Telemetry),
            "all" => Ok(CacheComponent::All),
            other => Err(format!(
                "unknown cache component {other:?}; expected one of \
                 blobs|views|lance|git-cache|telemetry|all"
            )),
        }
    }
}

/// Per-component byte sizes + blob accounting for the `.basemind/` cache.
#[derive(Debug, Clone, Serialize)]
pub struct CacheStats {
    /// Recursive byte size of the whole blob store: the namespace of every blob schema on disk and
    /// the un-namespaced blobs of older builds.
    pub blobs_bytes: u64,
    /// The part of [`Self::blobs_bytes`] in the namespace this binary reads and writes. The rest
    /// belongs to other installed versions or awaits the namespace sweep.
    pub blobs_current_bytes: u64,
    /// Recursive byte size of `views/`.
    pub views_bytes: u64,
    /// Recursive byte size of the repository group's code index (`cache/groups/<group>/index.fjall`,
    /// ADR-0028; under `v<minor>/` from 0.35 on), shared with the group's other worktrees. `0` when the workspace's group is unknown.
    pub group_index_bytes: u64,
    /// Recursive byte size of `lance/` and of the repository group's document retrieval stores
    /// (`cache/groups/<group>/lance/`, shared with the group's other worktrees).
    pub lance_bytes: u64,
    /// Recursive byte size of the memory notes' vector stores (`memory.lance/` in the repo group
    /// directory, every embedding model). `0` when the workspace has no marker naming its root.
    pub memory_vectors_bytes: u64,
    /// The repository group directory holding this repository's memory: the notes
    /// (`memory.fjall/`) and their vector stores (`memory.lance/`). `basemind memory clear` empties
    /// both. Absent when the workspace has no marker naming its root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_dir: Option<PathBuf>,
    /// Recursive byte size of the **on-disk** git cache (`git-cache/`). The git cache is a
    /// two-layer cache (RAM LRU + optional disk); this counts only the disk layer. A `0`
    /// therefore means nothing has been *persisted* — either no disk-backed git tool has run
    /// yet, or the server was started with `--no-git-cache-disk` (RAM-only by design), in
    /// which case live git-tool results are cached in RAM and legitimately leave no disk
    /// footprint. It is not, on its own, evidence that the git cache is unused.
    pub git_cache_bytes: u64,
    /// Recursive byte size of the sha-keyed `commit_files/` tier that this workspace shares with
    /// the other worktrees of its repository, kept under the main worktree's workspace directory.
    /// `0` for a main worktree or a workspace outside a repository, whose tier is already part of
    /// [`Self::git_cache_bytes`]. Not part of [`Self::total_bytes`]: the bytes belong to the main
    /// worktree's workspace and are counted there.
    pub git_cache_shared_bytes: u64,
    /// Byte size of `telemetry.jsonl` and its rotated generation `telemetry.jsonl.1`.
    pub telemetry_bytes: u64,
    /// Recursive byte size of the precomputed git-history index (`git-history.fjall/`). Added in
    /// 0.16: before that this directory (a sibling of `views/`, often hundreds of MB on a
    /// deep-history repo) was omitted, so the reported total undercounted `du` — the bug this
    /// field fixes.
    pub git_history_bytes: u64,
    /// Recursive byte size of the **entire** `.basemind/` tree, plus the blob store, the memory
    /// vector stores and the repository group's directory (`cache/groups/<group>/`), which live
    /// outside it. The per-component fields are a breakdown of it, and any bytes not
    /// attributed to a named component land in [`Self::other_bytes`]. Computed from the whole
    /// tree so a future uncounted directory can never silently shrink the reported footprint.
    pub total_bytes: u64,
    /// Bytes under `.basemind/` not attributed to any named component (`total_bytes` minus the
    /// sum of the component fields): the legacy top-level `index.msgpack`, lock/id/config
    /// sidecars, `.gitignore`, and anything a future version adds before it gets its own field.
    pub other_bytes: u64,
    /// Blob files in the current namespace (every suffix counts as one file).
    pub blob_count: usize,
    /// Blob files whose hex stem is referenced by no view — reclaimable by
    /// [`run_gc`](crate::store_gc::run_gc). Meaningful only when [`Self::blob_accounting_ok`] is
    /// `true`; `0` otherwise (not computed).
    pub orphan_blob_count: usize,
    /// Whether orphan accounting ran. `false` means a view index couldn't be read (stale schema
    /// or corruption), so [`Self::orphan_blob_count`] is `0` because it was skipped, NOT because
    /// there are no orphans — the size fields are still accurate. Re-scan to restore accounting.
    pub blob_accounting_ok: bool,
    /// Per-view indexed file count, keyed by view name. Empty entries are still listed.
    pub per_view_file_count: Vec<(String, usize)>,
    /// Current resident set size (physical RAM) of the process answering this call, in bytes.
    /// `None` when unreadable on this platform. Inside `basemind serve` this is the live MCP
    /// server; from the one-shot CLI it is that transient process. See [`crate::sysres`].
    pub rss_bytes: Option<u64>,
    /// Peak resident set size of the reporting process over its lifetime, in bytes; `None` when
    /// unreadable. See [`crate::sysres`].
    pub peak_rss_bytes: Option<u64>,
    /// Outcome and health of the most recent destructive GC attempt (persisted to
    /// `gc-state.json` by the daemon). `None` means no attempt has been recorded on this machine.
    pub last_gc: Option<crate::store_gc_budget::GcState>,
    /// Set when the configured cache budget is larger than the cache plus the free space on its
    /// volume, so the disk fills before eviction starts ([`crate::store_gc_budget::budget_disk_warning`]).
    /// Absent for a budget the disk can hold, the disk-aware default, or disabled enforcement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_warning: Option<String>,
    /// Recursive byte size of every repository group directory on the machine (`cache/repos/`:
    /// memory notes, their vector stores, shared base generations). Not part of
    /// [`Self::total_bytes`], not counted against the cache budget, and never collected.
    pub repo_groups_bytes: u64,
    /// Repository group directories on the machine.
    pub repo_groups: usize,
    /// Of [`Self::repo_groups`], those no workspace marker names: likely left by a clone that is
    /// gone, or named only by markers written before markers recorded their group. Report only.
    pub repo_groups_unnamed: usize,
    /// Per-view index databases of releases up to 0.33 (`views/<view>/index.fjall`) left in the
    /// workspaces on the machine. This release never reads one; the daemon's cache sweep removes
    /// them (ADR-0054). Report only.
    pub legacy_indexes: usize,
    /// Recursive byte size of those databases. Not part of [`Self::total_bytes`]: the share of this
    /// workspace is in [`Self::views_bytes`].
    pub legacy_index_bytes: u64,
    /// This workspace's index and vector bytes beside the per-workspace caps. Absent when no cap
    /// is set, so the report is unchanged without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_caps: Option<WorkspaceCapStats>,
}

/// A workspace's index and vector bytes against the caps of
/// [`WorkspaceCaps`](crate::store_gc_workspace_cap::WorkspaceCaps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceCapStats {
    /// Bytes of the workspace's views and its group's code index.
    pub index_bytes: u64,
    /// The index cap, when one is set.
    pub index_cap_bytes: Option<u64>,
    /// Bytes of the workspace's vector stores and its group's retrieval stores.
    pub vector_bytes: u64,
    /// The vector cap, when one is set.
    pub vector_cap_bytes: Option<u64>,
    /// Whether a cap that is set is exceeded: the budget pass evicts this workspace first.
    pub over_cap: bool,
}

/// What a component clear left in place on purpose.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ClearReport {
    /// Blob namespaces of a NEWER blob schema, which a `Blobs` clear never touches: they belong
    /// to a newer basemind sharing the cache.
    pub spared_newer_blob_namespaces: Vec<String>,
}

/// Clear a whole cache component. Reuses the store's existing wipe helpers where they
/// exist; mirrors the lance dir-wipe pattern for the (feature-gated) vector store.
///
/// `Blobs` clears the machine-global blob store (shared by every workspace): the current
/// namespace, the namespaces of older schemas and the un-namespaced blobs of older builds. All
/// other components are per-workspace under `basemind_dir`.
pub fn clear_component(
    data: &crate::data_root::DataRoot,
    basemind_dir: &Path,
    component: CacheComponent,
) -> Result<ClearReport, GcError> {
    clear_component_in(basemind_dir, component, &BlobStorePaths::global(data))
}

/// [`clear_component`] against an explicit blob store (used for the `Blobs` branch). Production
/// passes the global store; unit tests pass a per-test temp dir so a `Blobs` clear never wipes the
/// machine-global store nor races sibling tests that rely on content-addressed blobs surviving.
pub(crate) fn clear_component_in(
    basemind_dir: &Path,
    component: CacheComponent,
    blobs: &BlobStorePaths,
) -> Result<ClearReport, GcError> {
    let mut report = ClearReport::default();
    let _workspace = match component {
        CacheComponent::Blobs | CacheComponent::GitCache => None,
        _ => lock_workspace(basemind_dir)?,
    };
    match component {
        CacheComponent::Blobs => report.spared_newer_blob_namespaces = clear_blobs(blobs)?,
        CacheComponent::Views => remove_dir_if_exists(&basemind_dir.join(VIEWS_DIR))?,
        CacheComponent::Lance => clear_lance(basemind_dir)?,
        CacheComponent::GitCache => remove_dir_if_exists(&basemind_dir.join(crate::git_cache::GIT_CACHE_DIR))?,
        CacheComponent::Telemetry => {
            remove_file_if_exists(&basemind_dir.join(TELEMETRY_FILENAME))?;
            remove_file_if_exists(&basemind_dir.join(TELEMETRY_ROTATED_FILENAME))?;
        }
        CacheComponent::All => {
            clear_lance(basemind_dir)?;
            if basemind_dir.exists() {
                crate::store_lock::remove_dir_under_lock(basemind_dir).map_err(|source| GcError::Io {
                    path: basemind_dir.to_path_buf(),
                    source,
                })?;
            }
        }
    }
    Ok(report)
}

/// The workspace lock of `basemind_dir`, held through a clear of its components, so no writer
/// opens the index between the check and the delete. `None` when there is no workspace directory
/// (nothing of it to clear, and locking would create one); [`crate::store::StoreError::Locked`],
/// naming the holder, when a live writer holds it.
fn lock_workspace(basemind_dir: &Path) -> Result<Option<crate::store_lock::LockGuard>, GcError> {
    if !basemind_dir.exists() {
        return Ok(None);
    }
    Ok(Some(crate::store_lock::try_acquire_lock_as(
        basemind_dir,
        crate::store::LockHolder::Maintenance,
    )?))
}

/// Empty the current namespace (keeping its directory), remove the namespaces of older schemas
/// and the un-namespaced blob files. A newer schema's namespace is left alone and named in the
/// result; so is anything that is neither a namespace nor a blob file.
fn clear_blobs(blobs: &BlobStorePaths) -> Result<Vec<String>, GcError> {
    let mut spared = Vec::new();
    if !blobs.root.exists() {
        return Ok(spared);
    }
    for entry in read_dir(&blobs.root)? {
        let entry = entry.map_err(|source| GcError::Io {
            path: blobs.root.clone(),
            source,
        })?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            match namespace_schema(&name) {
                Some(schema) if schema > blobs.schema => spared.push(name),
                Some(schema) if schema == blobs.schema => wipe_blobs_in(&path)?,
                Some(_) => remove_dir_if_exists(&path)?,
                None => {}
            }
        } else if blob_stem(&name).is_some() {
            remove_file_if_exists(&path)?;
        }
    }
    spared.sort();
    Ok(spared)
}

/// Clear a single view by name: removes only `views/<name>/` (its `index.msgpack` + Fjall
/// trees), leaving every other view and the shared blob store intact. This is the targeted
/// counterpart to [`clear_component`]`(CacheComponent::Views)`, which removes the whole
/// `views/` directory.
///
/// The blobs a view referenced are NOT touched here — they are content-addressed and may be
/// shared with other views. Run [`run_gc`](crate::store_gc::run_gc) afterwards to reclaim any
/// now-orphaned blobs.
///
/// `name` is validated to be a single path component (no separators, no `..`) so a caller
/// can never escape the `views/` directory. Returns `Ok(())` even when the view does not
/// exist (idempotent), but errors on an invalid name.
pub fn clear_single_view(basemind_dir: &Path, name: &str) -> Result<(), GcError> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(GcError::Io {
            path: basemind_dir.join(VIEWS_DIR).join(name),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid view name {name:?}: must be a single path component"),
            ),
        });
    }
    let _workspace = lock_workspace(basemind_dir)?;
    remove_dir_if_exists(&basemind_dir.join(VIEWS_DIR).join(name))
}

/// Gather per-component sizes and blob accounting without mutating anything. The orphan
/// count reuses [`collect_referenced_hashes`] but never deletes. The configured budget is checked
/// against the disk ([`CacheStats::budget_warning`]).
pub fn cache_stats(data: &crate::data_root::DataRoot, basemind_dir: &Path) -> Result<CacheStats, GcError> {
    let mut stats = cache_stats_in(basemind_dir, &BlobStorePaths::global(data))?;
    // Advisory: a workspace that cannot be measured must not cost the stats already collected.
    match crate::store_gc_budget::cache_budget_warning(data, crate::store_gc_budget::cache_budget()) {
        Ok(warning) => stats.budget_warning = warning,
        Err(error) => tracing::warn!(%error, "could not measure the cache against its budget; no budget warning"),
    }
    Ok(stats)
}

/// [`cache_stats`] against an explicit blob store. Production passes the global store; unit
/// tests pass a per-test temp dir so they neither read the machine-global blob store nor race
/// each other on it.
pub(crate) fn cache_stats_in(basemind_dir: &Path, blobs: &BlobStorePaths) -> Result<CacheStats, GcError> {
    let namespace = blobs.current();
    let referenced = match collect_referenced_hashes(basemind_dir) {
        Ok(set) => Some(set),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "cache_stats: could not read a view index (stale schema or corrupt); \
                 reporting sizes only, orphan accounting skipped"
            );
            None
        }
    };
    let blob_accounting_ok = referenced.is_some();

    let mut blob_count = 0usize;
    let mut orphan_blob_count = 0usize;
    for item in FsBlobStore::new(&namespace).items() {
        // A twin of a blob in place is one more blob file under the namespace, and the count has
        // always included it; only the sweep reaps it.
        let (tier, hash) = match item.map_err(GcError::Store)? {
            BlobItem::Blob(entry) => (entry.tier, entry.hash),
            BlobItem::Stray(stray) if stray.kind == BlobStrayKind::DisplacedTwin => {
                match BlobTier::parse_file_name(&stray.name) {
                    Some(found) => found,
                    None => continue,
                }
            }
            BlobItem::Stray(_) => continue,
        };
        blob_count += 1;
        let hash_hex = hashing::hex_buf(&hash);
        if let Some(referenced) = &referenced
            && !referenced.keeps_tier(tier, hashing::hex_str(&hash_hex))
        {
            orphan_blob_count += 1;
        }
    }

    let blobs_bytes = dir_size(&blobs.root)?;
    let blobs_current_bytes = dir_size(&namespace)?;
    let memory_dir = crate::store::read_workspace_marker(basemind_dir)
        .map(|marker| crate::store_layout::repo_group_dir(&marker.root));
    let memory_vectors_bytes = match &memory_dir {
        Some(dir) => dir_size(&dir.join(crate::store_layout::MEMORY_VECTORS_DIR))?,
        None => 0,
    };
    let views_bytes = dir_size(&basemind_dir.join(VIEWS_DIR))?;
    let group_dir = crate::store_layout::group_dir_of(basemind_dir);
    let (group_bytes, group_index_bytes, group_lance_bytes) = match &group_dir {
        Some(dir) => (
            dir_size(dir)?,
            dir_size(&crate::store_layout::group_index_path_in(dir))?,
            dir_size(&dir.join(crate::store_layout::GROUP_LANCE_DIR))?
                + dir_size(&dir.join(crate::store_layout::GROUP_CODE_LANCE_DIR))?,
        ),
        None => (0, 0, 0),
    };
    let lance_bytes = dir_size(&basemind_dir.join("lance"))? + group_lance_bytes;
    let git_cache_bytes = dir_size(&basemind_dir.join(crate::git_cache::GIT_CACHE_DIR))?;
    let git_cache_shared_bytes = shared_commit_files_bytes(basemind_dir)?;
    let telemetry_bytes =
        file_size(&basemind_dir.join(TELEMETRY_FILENAME))? + file_size(&basemind_dir.join(TELEMETRY_ROTATED_FILENAME))?;
    let git_history_bytes = dir_size(&basemind_dir.join(crate::git_history::GIT_HISTORY_DIR))?;

    let total_bytes = dir_size(basemind_dir)? + blobs_bytes + memory_vectors_bytes + group_bytes;
    let accounted = blobs_bytes
        + views_bytes
        + group_index_bytes
        + lance_bytes
        + memory_vectors_bytes
        + git_cache_bytes
        + telemetry_bytes
        + git_history_bytes;
    let other_bytes = total_bytes.saturating_sub(accounted);

    let rss = crate::sysres::sample();
    let groups = repo_group_report(&blobs.repos, basemind_dir.parent())?;
    let legacy = match basemind_dir.parent() {
        Some(workspaces) => crate::store_gc_legacy_views::legacy_indexes_in(workspaces)?,
        None => crate::store_gc_legacy_views::LegacyIndexes::default(),
    };

    Ok(CacheStats {
        blobs_bytes,
        blobs_current_bytes,
        views_bytes,
        group_index_bytes,
        lance_bytes,
        memory_vectors_bytes,
        memory_dir,
        git_cache_bytes,
        git_cache_shared_bytes,
        telemetry_bytes,
        git_history_bytes,
        total_bytes,
        other_bytes,
        blob_count,
        orphan_blob_count,
        blob_accounting_ok,
        per_view_file_count: per_view_file_count(basemind_dir)?,
        rss_bytes: rss.current_bytes,
        peak_rss_bytes: rss.peak_bytes,
        last_gc: crate::store_gc_budget::read_gc_state_at(&blobs.gc_state),
        budget_warning: None,
        repo_groups_bytes: groups.bytes,
        repo_groups: groups.count,
        repo_groups_unnamed: groups.unnamed,
        legacy_indexes: legacy.count,
        legacy_index_bytes: legacy.bytes,
        workspace_caps: workspace_cap_stats(views_bytes + group_index_bytes, lance_bytes),
    })
}

/// The workspace's bytes against the configured caps; `None` when no cap is set.
fn workspace_cap_stats(index_bytes: u64, vector_bytes: u64) -> Option<WorkspaceCapStats> {
    let caps = crate::store_gc_workspace_cap::WorkspaceCaps::current();
    caps.is_set().then(|| WorkspaceCapStats {
        index_bytes,
        index_cap_bytes: caps.index_bytes,
        vector_bytes,
        vector_cap_bytes: caps.vector_bytes,
        over_cap: caps.exceeded_by(crate::store_gc_workspace_cap::WorkspaceUsage {
            index_bytes,
            vector_bytes,
        }),
    })
}

/// Size of the `commit_files/` tier a linked worktree shares with its repository, `0` when the
/// workspace owns its tier or its marker names no root.
fn shared_commit_files_bytes(basemind_dir: &Path) -> Result<u64, GcError> {
    let Some(marker) = crate::store::read_workspace_marker(basemind_dir) else {
        return Ok(0);
    };
    let shared = crate::git_history::shared_history_basemind_dir(&marker.root);
    if shared == basemind_dir {
        return Ok(0);
    }
    dir_size(
        &shared
            .join(crate::git_cache::GIT_CACHE_DIR)
            .join(crate::git_cache_disk::Subdir::CommitFiles.name()),
    )
}

/// What [`cache_stats`] says about `repos/`.
struct RepoGroups {
    bytes: u64,
    count: usize,
    unnamed: usize,
}

/// Size and count the group directories under `repos`, and how many no workspace marker under
/// `workspaces` names. Reads markers only; touches nothing.
fn repo_group_report(repos: &Path, workspaces: Option<&Path>) -> Result<RepoGroups, GcError> {
    let named: ahash::AHashSet<String> = workspaces
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|workspace| crate::store::read_workspace_marker(&workspace.path())?.group)
        .collect();
    let mut report = RepoGroups {
        bytes: 0,
        count: 0,
        unnamed: 0,
    };
    if !repos.is_dir() {
        return Ok(report);
    }
    for entry in read_dir(repos)?.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        report.bytes += dir_size(&path)?;
        report.count += 1;
        if !named.contains(entry.file_name().to_string_lossy().as_ref()) {
            report.unnamed += 1;
        }
    }
    Ok(report)
}

/// Per-view indexed file count. A view whose index is missing or unreadable contributes a
/// `0` so the operator still sees the view listed.
fn per_view_file_count(basemind_dir: &Path) -> Result<Vec<(String, usize)>, GcError> {
    let mut out = Vec::new();
    let views_dir = basemind_dir.join(VIEWS_DIR);
    if !views_dir.exists() {
        return Ok(out);
    }
    for entry in read_dir(&views_dir)? {
        let entry = entry.map_err(|source| GcError::Io {
            path: views_dir.clone(),
            source,
        })?;
        let view_dir = entry.path();
        if !view_dir.is_dir() {
            continue;
        }
        let name = view_dir.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_string();
        let count = read_index(&view_dir).ok().flatten().map_or(0, |idx| idx.files.len());
        out.push((name, count));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Remove the workspace's vector stores: `lance/`, the repository group's document retrieval and
/// code-chunk stores (shared with the group's other worktrees, whose next scans rebuild the rows
/// from the cached blobs) and the per-view stores of earlier builds. Feature-gated: the stores only exist
/// in intelligence builds, so on a code-only build this is a no-op.
///
/// The group stores are written by whichever process holds the group lock, for any worktree of the
/// group, so they are removed under that lock, and a live holder refuses the clear
/// ([`crate::store::StoreError::Locked`]). The caller holds this workspace's lock.
#[cfg(feature = "intelligence")]
fn clear_lance(basemind_dir: &Path) -> Result<(), GcError> {
    #[cfg(feature = "documents")]
    if let Ok(views) = std::fs::read_dir(basemind_dir.join(VIEWS_DIR)) {
        for view in views.flatten() {
            remove_dir_if_exists(&view.path().join(crate::store_layout::RETRIEVAL_DIR))?;
        }
    }
    for group_store in [
        crate::store_layout::group_lance_dir_of(basemind_dir),
        crate::store_layout::group_code_lance_dir_of(basemind_dir),
    ]
    .into_iter()
    .flatten()
    {
        if group_store.exists()
            && let Some(group_dir) = group_store.parent()
        {
            let _group = crate::store_lock::try_acquire_lock_as(group_dir, crate::store::LockHolder::Maintenance)?;
            remove_dir_if_exists(&group_store)?;
        }
    }
    remove_dir_if_exists(&basemind_dir.join(crate::store::LANCE_DIR))
}

/// No-op on builds without the vector store compiled in.
#[cfg(not(feature = "intelligence"))]
fn clear_lance(_basemind_dir: &Path) -> Result<(), GcError> {
    Ok(())
}

fn remove_dir_if_exists(dir: &Path) -> Result<(), GcError> {
    if dir.exists() {
        std::fs::remove_dir_all(dir).map_err(|source| GcError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<(), GcError> {
    if path.exists() {
        std::fs::remove_file(path).map_err(|source| GcError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

/// On-disk (allocated) size of a filesystem entry, matching what `du` reports.
///
/// Uses the allocated block count (`blocks × 512`) on Unix rather than the apparent length
/// (`metadata().len()`). This matters because Fjall keeps **sparse** journal files: their apparent
/// length can be tens of MB while only a few hundred KB of blocks are actually allocated. Summing
/// apparent lengths over-reported the footprint many-fold (e.g. a 9.6 MB `.basemind/` read as
/// ~132 MB); block size is the ground truth that reconciles to `du`. On non-Unix we fall back to
/// the apparent length (no portable block API).
#[cfg(unix)]
fn on_disk_size(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn on_disk_size(meta: &std::fs::Metadata) -> u64 {
    meta.len()
}

/// On-disk size of a single file, or `0` if it is absent.
fn file_size(path: &Path) -> Result<u64, GcError> {
    if !path.exists() {
        return Ok(0);
    }
    let meta = std::fs::symlink_metadata(path).map_err(|source| GcError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(on_disk_size(&meta))
}

/// Recursive on-disk size of a directory tree, matching `du`: counts the allocated blocks of every
/// entry — the directory's own inode blocks included — via [`on_disk_size`]. Returns `0` for a
/// missing directory; follows no symlinks (counts the link entry itself, like `du` without `-L`).
pub(crate) fn dir_size(dir: &Path) -> Result<u64, GcError> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut total = std::fs::symlink_metadata(dir).map(|m| on_disk_size(&m)).unwrap_or(0);
    for entry in read_dir(dir)? {
        let entry = entry.map_err(|source| GcError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(GcError::Io {
                    path: path.clone(),
                    source,
                });
            }
        };
        if meta.is_dir() {
            total += dir_size(&path)?;
        } else {
            total += on_disk_size(&meta);
        }
    }
    Ok(total)
}
