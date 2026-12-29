//! `Workspace::open`: everything a workspace needs under an [`Engine`], from one [`WorkspaceSpec`].
//!
//! The spec holds per-workspace data only: the source, the view, the config, the options and the
//! host's hooks. The engine holds what every workspace of a process shares.
//!
//! A minimal embedding, with the process configuration installed by [`Engine::new`]:
//!
//! ```no_run
//! # use basemind_engine::config::engine::EngineConfig;
//! # use basemind_engine::data_root::DataRoot;
//! # use basemind_engine::engine::{Engine, Workspace};
//! # use basemind_engine::engine::workspace::WorkspaceSpec;
//! # fn demo(home: &std::path::Path, repo: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
//! let engine = Engine::new(EngineConfig::new(DataRoot::new(home)))?;
//! let workspace = Workspace::open(&engine, WorkspaceSpec::path(repo).run_boot_scan(true))?;
//! # let _ = workspace;
//! # Ok(())
//! # }
//! ```
//!
//! A workspace opened with [`OpenOptions::background`] over an existing index returns with its map
//! still empty and [`Workspace::cache_warming`] set: `open` does not build the map, so the host
//! owes the warm. Run [`Workspace::warm`] (on a thread of its own, to keep serving meanwhile); until
//! it returns, [`Workspace::wait_for_warm`] waits and queries see the empty map.
//!
//! To wait for a workspace to be ready, read [`Workspace::lifecycle`], block on
//! [`Workspace::wait_for_warm`] once the warm runs, or build the map on first use with
//! [`Workspace::build_map_on_demand`] when [`OpenOptions::lazy_cache`] is set.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::{Config, ConfigError};
use crate::engine::workspace::{BootScan, OpenOptions, boot_plan};
use crate::engine::{Engine, EngineError, Workspace};
use crate::git::Repo;
use crate::git_cache::GitCache;
use crate::scanner::EmbedMode;
use crate::store::{SharedLock, Store, VIEW_WORKING};
use crate::store_blob_backend::SharedBlobStore;
use crate::store_lock::LockHolder;
use crate::workspace_id::{GroupId, StoreIdentity, WorkspaceId};

/// LRU capacity per git-cache category for a workspace opened through [`Workspace::open`].
const GIT_CACHE_MEM: usize = 256;

/// A git-history sync the host runs when a history read finds the index behind HEAD. It may capture
/// the host's state.
pub type HistorySync = Arc<dyn Fn(&Workspace) + Send + Sync>;

/// Resolves the owner of a workspace's `individual` memory notes from its root. Read only by a
/// build with the `memory` feature.
pub type MemoryOwner = Arc<dyn Fn(&Path) -> String + Send + Sync>;

/// Where a workspace's files come from.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkspaceSource {
    /// A directory on disk.
    Path(PathBuf),
}

/// Where a workspace's [`Config`] comes from.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub enum ConfigSource {
    /// The built-in defaults.
    Defaults,
    /// The workspace's `basemind.toml` under the trust rules, the defaults when it has none.
    #[default]
    File,
    /// A config the host built.
    Explicit(Arc<Config>),
}

/// The callbacks a host hands a workspace. Closures, so they can capture host state.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct Hooks {
    /// Brings the git-history index up to HEAD; without one a history read live-walks.
    pub history_sync: Option<HistorySync>,
    /// Names the owner of the workspace's `individual` memory notes; without one the owner is
    /// [`OpenOptions::memory_owner`].
    pub memory_owner: Option<MemoryOwner>,
}

impl fmt::Debug for Hooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hooks")
            .field("history_sync", &self.history_sync.is_some())
            .field("memory_owner", &self.memory_owner.is_some())
            .finish()
    }
}

impl Hooks {
    /// Set the git-history sync.
    #[must_use]
    pub fn history_sync(mut self, sync: impl Fn(&Workspace) + Send + Sync + 'static) -> Self {
        self.history_sync = Some(Arc::new(sync));
        self
    }

    /// Set the memory-owner resolver.
    #[must_use]
    pub fn memory_owner(mut self, owner: impl Fn(&Path) -> String + Send + Sync + 'static) -> Self {
        self.memory_owner = Some(Arc::new(owner));
        self
    }
}

impl From<fn(&Workspace)> for Hooks {
    fn from(sync: fn(&Workspace)) -> Self {
        Self::default().history_sync(sync)
    }
}

/// Everything per-workspace that [`Workspace::open`] needs.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct WorkspaceSpec {
    /// The files the workspace indexes.
    pub source: WorkspaceSource,
    /// The index view; [`VIEW_WORKING`] by default.
    pub view: String,
    /// Where the workspace's config comes from.
    pub config: ConfigSource,
    /// Which background facilities the host runs and how the index is written.
    pub options: OpenOptions,
    /// The host's callbacks.
    pub hooks: Hooks,
    /// The caller-supplied workspace identity; derived from the root when `None`.
    pub workspace_id: Option<WorkspaceId>,
    /// The caller-supplied group identity; derived from the root when `None`.
    pub group_id: Option<GroupId>,
    /// The lock the store takes; an advisory `flock` on the cache directory when `None`.
    pub lock: Option<SharedLock>,
    /// The store blobs are read from; the filesystem blob cache of the data home when `None`.
    pub blob_store: Option<SharedBlobStore>,
    /// Run the scan the index owes at open ([`BootScan`]) before returning, instead of leaving it to
    /// the caller ([`Workspace::open_with_plan`]).
    pub run_boot_scan: bool,
}

impl WorkspaceSpec {
    /// A spec for the working tree at `root`: config from its `basemind.toml`, default options, no
    /// hooks, no boot scan.
    pub fn path(root: impl Into<PathBuf>) -> Self {
        Self {
            source: WorkspaceSource::Path(root.into()),
            view: VIEW_WORKING.to_owned(),
            config: ConfigSource::default(),
            options: OpenOptions::default(),
            hooks: Hooks::default(),
            workspace_id: None,
            group_id: None,
            lock: None,
            blob_store: None,
            run_boot_scan: false,
        }
    }

    /// Name the workspace's cache directory by `id` instead of by its path.
    #[must_use]
    pub fn workspace_id(mut self, id: WorkspaceId) -> Self {
        self.workspace_id = Some(id);
        self
    }

    /// Take the workspace write lock through `lock`, for a host where `flock` is unreliable (some
    /// network mounts). A lock that refuses fails the open with the store-busy error.
    #[must_use]
    pub fn lock(mut self, lock: SharedLock) -> Self {
        self.lock = Some(lock);
        self
    }

    /// Read blobs through `blobs` instead of the filesystem blob cache, for a host that keeps them
    /// elsewhere or a test over an in-memory store. Blob writes and sweeps still address the
    /// filesystem cache.
    #[must_use]
    pub fn blob_store(mut self, blobs: SharedBlobStore) -> Self {
        self.blob_store = Some(blobs);
        self
    }

    /// Name the workspace's repository group by `id` instead of by its path. An id must be unique
    /// among the engines that share a data home: two that supply the same one share a group index
    /// and the memory notes.
    #[must_use]
    pub fn group_id(mut self, id: GroupId) -> Self {
        self.group_id = Some(id);
        self
    }

    /// Open the named index view.
    #[must_use]
    pub fn view(mut self, view: impl Into<String>) -> Self {
        self.view = view.into();
        self
    }

    /// Take the config from `config`.
    #[must_use]
    pub fn config(mut self, config: ConfigSource) -> Self {
        self.config = config;
        self
    }

    /// Open with `options`.
    #[must_use]
    pub fn options(mut self, options: OpenOptions) -> Self {
        self.options = options;
        self
    }

    /// Open with `hooks`.
    #[must_use]
    pub fn hooks(mut self, hooks: Hooks) -> Self {
        self.hooks = hooks;
        self
    }

    /// Whether [`Workspace::open`] runs the boot scan the index owes.
    #[must_use]
    pub fn run_boot_scan(mut self, run: bool) -> Self {
        self.run_boot_scan = run;
        self
    }
}

impl OpenOptions {
    /// The host keeps the workspace fresh in the background.
    #[must_use]
    pub fn background(mut self, background: bool) -> Self {
        self.background = background;
        self
    }

    /// The store is opened without the write lock.
    #[must_use]
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Another process writes the index for this one.
    #[must_use]
    pub fn forwards_writes(mut self, forwards_writes: bool) -> Self {
        self.forwards_writes = forwards_writes;
        self
    }

    /// Build the in-RAM map on the first call that reads it.
    #[must_use]
    pub fn lazy_cache(mut self, lazy_cache: bool) -> Self {
        self.lazy_cache = lazy_cache;
        self
    }

    /// The git-history sync as a function pointer; [`Hooks::history_sync`] takes a closure.
    #[must_use]
    pub fn history_sync(mut self, sync: Option<fn(&Workspace)>) -> Self {
        self.history_sync = sync;
        self
    }

    /// The memory-owner resolver as a function pointer; [`Hooks::memory_owner`] takes a closure.
    #[must_use]
    pub fn memory_owner(mut self, owner: fn(&Path) -> String) -> Self {
        self.memory_owner = owner;
        self
    }
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            background: false,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "local".to_owned(),
        }
    }
}

impl Workspace {
    /// Open or create everything a workspace needs under `engine`, and settle the boot scan: run it
    /// when [`WorkspaceSpec::run_boot_scan`] is set. [`Workspace::open_with_plan`] returns the scan
    /// still owed instead. Revision views open read-only; index a revision from the working workspace.
    ///
    /// # Errors
    ///
    /// [`EngineError::Unavailable`] when the store, the cache, the config or the boot scan fails,
    /// or when `engine` keeps another data home than the one stores open under.
    pub fn open(engine: &Engine, spec: WorkspaceSpec) -> Result<Workspace, EngineError> {
        Self::open_with_plan(engine, spec).map(|(workspace, _owed)| workspace)
    }

    /// [`Workspace::open`], also returning the [`BootScan`] the index still owes: [`BootScan::None`]
    /// when the spec ran it or none was due.
    pub fn open_with_plan(engine: &Engine, spec: WorkspaceSpec) -> Result<(Workspace, BootScan), EngineError> {
        let WorkspaceSpec {
            source: WorkspaceSource::Path(root),
            view,
            config,
            mut options,
            hooks,
            workspace_id,
            group_id,
            lock,
            blob_store,
            run_boot_scan,
        } = spec;
        if view.starts_with("rev-") {
            options.read_only = true;
            options.forwards_writes = false;
        }
        require_process_home(engine)?;
        let config = resolve_config(&root, config)?;
        let identity = StoreIdentity::resolve(&root, workspace_id, group_id);
        let store = open_store(&root, &view, &options, identity, lock.unwrap_or_default())?;
        let store = match blob_store {
            Some(blobs) => store.with_blob_store(blobs),
            None => store,
        };
        let basemind_dir = store.basemind_dir.clone();
        let repo = Repo::discover(&root).ok().map(Arc::new);
        let git_cache = Arc::new(
            GitCache::open(&basemind_dir, GIT_CACHE_MEM, false)
                .map_err(|e| EngineError::unavailable(format!("open the git cache: {e}")))?,
        );
        let git_history = open_history(&root, repo.is_some(), &options, &basemind_dir);
        let plan = boot_plan(&store, &options);
        let mut workspace = Workspace::new(store, root, config, repo, git_cache, git_history, options);
        engine.equip(&workspace);
        apply_hooks(&mut workspace, hooks);
        let owed = match plan.scan {
            BootScan::None => BootScan::None,
            _ if run_boot_scan => {
                workspace.rescan(None, EmbedMode::Inline, false)?;
                BootScan::None
            }
            scan => scan,
        };
        Ok((workspace, owed))
    }
}

/// Stores open under the process's data home until the per-engine context reaches them, so an
/// engine that keeps another home cannot open one.
fn require_process_home(engine: &Engine) -> Result<(), EngineError> {
    let process = crate::data_root::DataRoot::current();
    if engine.data_root().same_home(&process) {
        return Ok(());
    }
    Err(EngineError::unavailable(format!(
        "the engine keeps the data home {}, but workspaces open under the process data home {}",
        engine.data_root().path().display(),
        process.path().display()
    )))
}

fn resolve_config(root: &Path, source: ConfigSource) -> Result<Arc<Config>, EngineError> {
    match source {
        ConfigSource::Explicit(config) => Ok(config),
        ConfigSource::Defaults => Ok(Arc::new(crate::config::default_for_root(root))),
        ConfigSource::File => match crate::config::load(root) {
            Ok(config) => Ok(Arc::new(config)),
            Err(ConfigError::NotFound(_)) => Ok(Arc::new(crate::config::default_for_root(root))),
            Err(error) => Err(EngineError::unavailable(format!("load basemind.toml: {error}"))),
        },
    }
}

fn open_store(
    root: &Path,
    view: &str,
    options: &OpenOptions,
    identity: StoreIdentity,
    lock: SharedLock,
) -> Result<Store, EngineError> {
    let opened = if options.read_only {
        Store::open_read_only_with_identity(root, view, identity)
    } else {
        Store::open_with_lock(root, view, LockHolder::Serve, identity, lock)
    };
    opened.map_err(|e| EngineError::unavailable(format!("open the store: {e}")))
}

/// The git-history handle: opened when this process may write the index (or the index exists),
/// absent when history reads should live-walk. `held_dir` is the cache directory whose writer lock
/// this opening already holds; a lock there is this workspace's own, not another writer's.
fn open_history(
    root: &Path,
    has_repo: bool,
    options: &OpenOptions,
    held_dir: &Path,
) -> Option<Arc<crate::git_history::GitHistoryIndex>> {
    if !has_repo || !crate::git_history::index_enabled() {
        return None;
    }
    let dir = crate::git_history::shared_history_basemind_dir(root);
    if options.read_only || (!options.background && !crate::git_history::GitHistoryIndex::exists(&dir)) {
        return None;
    }
    let opened = if options.background {
        crate::git_history::GitHistoryIndex::open(&dir)
    } else if dir != held_dir && crate::store_lock::writer_lock_is_held(&dir) {
        return None;
    } else {
        crate::git_history::GitHistoryIndex::open_once(&dir)
    };
    match opened {
        Ok(index) => Some(Arc::new(index)),
        Err(error) => {
            tracing::warn!(?error, "git-history index unavailable; tools will live-walk");
            None
        }
    }
}

fn apply_hooks(workspace: &mut Workspace, hooks: Hooks) {
    if let Some(sync) = hooks.history_sync {
        workspace.history_sync = Some(sync);
    }
    #[cfg(feature = "memory")]
    if let Some(owner) = hooks.memory_owner {
        workspace.memory_owner = owner(&workspace.root);
    }
    #[cfg(not(feature = "memory"))]
    let _ = hooks.memory_owner;
}
