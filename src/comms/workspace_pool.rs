//! The daemon's hot-index pool, transport shell: the hosted READ STACKS the engine's synchronous
//! pool keeps warm, the notification its cleanup task waits on, and the daemon wiring.
//!
//! Front-ends (`basemind serve`) open each workspace's store *read-only* and forward every write
//! (scan / rescan) to the daemon over the socket. The daemon runs those scans through the engine's
//! [`WorkspacePool`](basemind_engine::engine::workspace_pool::WorkspacePool), which keeps each hot
//! workspace's read-write store open behind its own lock (the machine's sole fjall writer). That
//! core lives in `basemind-engine`; this module is its shell and delegates to it.
//!
//! What stays here is everything that is neither synchronous nor engine-shaped: the O(corpus) read
//! stack each hosted workspace builds over its writer entry (`tokio::sync::Mutex` slots, the build
//! gate, the host's git history), the `tokio::sync::Notify` the cleanup task waits on, and the
//! per-connection guard a live rmcp session pins. The core asks this shell, through
//! [`HostedStacks`], whether a workspace is pinned by a live connection and tells it when an entry
//! leaves the pool.

#![allow(
    clippy::result_large_err,
    reason = "WorkspacePoolError carries the engine's store and scan errors, which exceed clippy's 128-byte limit on Windows"
)]

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ahash::{AHashMap, AHashSet};
use tracing::Instrument;

use basemind_engine::config::{ComponentInstall, ConfigV1};
use basemind_engine::engine::workspace_pool::WorkspacePool as EnginePool;
use basemind_engine::path::RelPath;
#[cfg(test)]
use basemind_engine::scanner::ScanCancel;
use basemind_engine::scanner::ScanStats;
#[cfg(test)]
use basemind_engine::store;
use basemind_engine::store::{StatusSidecar, read_status_sidecar};

pub use basemind_engine::engine::workspace_pool::{
    AccessedWorkspace, CleanupSignal, DEFAULT_HOT_CAP, HostedStacks, WorkspaceEntry, WorkspacePoolError,
};
pub use basemind_engine::pool_config::PoolConfig;

pub(crate) use crate::workspace_target::WorkspaceTarget;

/// One workspace's hosted read stack state: the stack itself, the config digest it was built from,
/// and how many relay connections are served from it.
#[derive(Default)]
pub(crate) struct StackSlot {
    slot: tokio::sync::Mutex<Option<crate::mcp::HostedReadStack>>,
    digest: Mutex<Option<String>>,
    active_conns: AtomicUsize,
}

impl StackSlot {
    /// The config digest the current stack was built from, for a later connection that must tell a
    /// superseded stack from a current one.
    pub(crate) fn digest(&self) -> Option<String> {
        self.digest.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Record the digest of the config the stack was built from.
    pub(crate) fn set_digest(&self, digest: String) {
        *self.digest.lock().unwrap_or_else(PoisonError::into_inner) = Some(digest);
    }

    /// Connections currently served from this stack.
    pub(crate) fn live_conns(&self) -> usize {
        self.active_conns.load(Ordering::Acquire)
    }

    /// Whether a stack is held.
    pub(crate) fn warm(&self) -> bool {
        self.slot.try_lock().is_ok_and(|slot| slot.is_some())
    }

    /// Advance the served workspace's generation after a pass wrote resolution rows without a full
    /// scan, so its cached import graph, symbol ids and cursors are rebuilt.
    ///
    /// Non-blocking by construction, like [`Self::warm`] and [`Self::shed`]: a held lock is a stack
    /// being built or handed out, and that stack is built over the current index anyway.
    pub(crate) fn index_changed(&self) {
        let Ok(held) = self.slot.try_lock() else {
            return;
        };
        if let Some(hosted) = held.as_ref() {
            hosted.shared().workspace.note_index_changed();
        }
    }
}

/// The hosted read stacks of every hot workspace, keyed by workspace id. A workspace can leave the
/// core's map and this one independently (a stack is shed on a shorter clock); the core's eviction
/// tells this map through [`HostedStacks::evicted`].
#[derive(Default)]
pub(crate) struct ReadStacks {
    map: Mutex<AHashMap<String, Arc<StackSlot>>>,
}

impl ReadStacks {
    /// The slot for `key`, created on first use.
    pub(crate) fn slot(&self, key: &str) -> Arc<StackSlot> {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(map.entry(key.to_owned()).or_default())
    }

    /// The slot for `key` if it exists, without creating one.
    pub(crate) fn get(&self, key: &str) -> Option<Arc<StackSlot>> {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    /// Number of workspaces currently holding a warm hosted read stack.
    #[cfg(test)]
    pub(crate) fn warm(&self) -> usize {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|slot| slot.warm())
            .count()
    }

    /// Every slot currently tracked, for the trim and the drain.
    pub(crate) fn slots(&self) -> Vec<(String, Arc<StackSlot>)> {
        self.map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(key, slot)| (key.clone(), Arc::clone(slot)))
            .collect()
    }
}

impl HostedStacks for ReadStacks {
    fn live_conns(&self, key: &str) -> usize {
        self.get(key).map_or(0, |slot| slot.live_conns())
    }

    fn warm(&self, key: &str) -> bool {
        self.get(key).is_some_and(|slot| slot.warm())
    }

    fn evicted(&self, key: &str) {
        self.map.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
    }

    fn shed(&self, key: &str) -> bool {
        let Some(slot) = self.get(key) else {
            return false;
        };
        let Ok(mut held) = slot.slot.try_lock() else {
            return false;
        };
        held.take().is_some()
    }

    fn config_changed(&self, key: &str) {
        let Some(slot) = self.get(key) else {
            return;
        };
        if slot.live_conns() != 0 {
            return;
        }
        if let Ok(mut held) = slot.slot.try_lock() {
            *held = None;
            crate::allocator::request_release();
        }
    }

    fn index_changed(&self, key: &str) {
        if let Some(slot) = self.get(key) {
            slot.index_changed();
        }
    }
}

/// The daemon's cleanup signal: the engine core raises it after a pass that displaced artifacts and
/// the daemon's cleanup task waits on the `Notify`.
struct NotifySignal(Arc<tokio::sync::Notify>);

impl CleanupSignal for NotifySignal {
    fn notify(&self) {
        self.0.notify_one();
    }
}

/// RAII guard for one live relay connection to a hosted workspace. Held for the lifetime of the
/// rmcp session; its [`Drop`] decrements the workspace's live-connection count so the eviction
/// sweep can reclaim the entry once the last connection drains.
pub(crate) struct ServeConnGuard {
    entry: Arc<WorkspaceEntry>,
    slot: Arc<StackSlot>,
}

impl Drop for ServeConnGuard {
    fn drop(&mut self) {
        // A session uses its workspace until it ends, so the idle clocks start here, not at the
        // connect: a long session must not leave a stack that looks as old as the session.
        self.entry.touch();
        self.slot.active_conns.fetch_sub(1, Ordering::AcqRel);
        // A session's per-connection buffers are freed here; the idle sweep returns their pages.
        crate::allocator::request_release();
    }
}

/// The daemon's pool: the engine's synchronous core plus the hosted read stacks, the cleanup signal
/// and the response rendering the daemon wires around it.
pub(crate) struct WorkspacePool {
    core: EnginePool,
    stacks: Arc<ReadStacks>,
    cleanup: Arc<tokio::sync::Notify>,
    /// The workspaces a background component install is running for, by pool key: one per
    /// workspace, so a rescan that lands mid-download joins it instead of repeating it.
    component_installs: Mutex<AHashSet<String>>,
    /// The component each workspace's scan reported falling back from, by pool key. The status
    /// sidecar says the same for the pass that wrote it, but a later scoped pass of another language
    /// overwrites `resolution_degraded` without resolving the component's files, so the obligation
    /// lives here until an install succeeds or the config stops allowing it.
    component_owed: Mutex<AHashMap<String, String>>,
    /// How many scans consulted [`Self::spawn_component_install`]. The test seam for the daemon's
    /// after-scan wiring: a build with no component lock has nothing else to observe.
    #[cfg(test)]
    install_checks: AtomicUsize,
}

impl Deref for WorkspacePool {
    type Target = EnginePool;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl WorkspacePool {
    /// Construct an empty pool bounded at `cap` hot workspaces, with the default warm read-stack
    /// cap and idle clock.
    #[cfg(test)]
    pub(crate) fn new(cap: usize) -> Self {
        Self::with_config(PoolConfig::default().with_hot_cap(cap))
    }

    /// The pool the installed [`EngineConfig`](crate::engine::EngineConfig) bounds: the daemon's one
    /// construction, so the caps the CLI read from the environment and the user settings reach it.
    pub(crate) fn from_engine_config() -> Self {
        Self::with_config(crate::config::engine::current().pool)
    }

    /// Construct an empty pool bounded by `config`.
    ///
    /// The config also sizes the daemon's scan slots ([`PoolConfig::scan_slots`]) and read-stack
    /// build slots ([`PoolConfig::build_slots`]). Both are process-wide and the first pool built
    /// decides them: one gate serves every workspace in the process, and resizing it under work it
    /// already admitted would break the bound. A later pool with a different `scan_slots` or
    /// `build_slots` serves its own workspaces under the first pool's counts.
    pub(crate) fn with_config(config: PoolConfig) -> Self {
        crate::comms::scan_slots::configure(&config);
        crate::mcp::background_pool::configure_build_slots(config.build_slots);
        let stacks = Arc::new(ReadStacks::default());
        let cleanup = Arc::new(tokio::sync::Notify::new());
        let mut core = EnginePool::with_config(config);
        core.set_hosted(Arc::clone(&stacks) as Arc<dyn HostedStacks>);
        core.set_cleanup_signal(Arc::new(NotifySignal(Arc::clone(&cleanup))));
        Self {
            core,
            stacks,
            cleanup,
            component_installs: Mutex::new(AHashSet::new()),
            component_owed: Mutex::new(AHashMap::new()),
            #[cfg(test)]
            install_checks: AtomicUsize::new(0),
        }
    }

    /// Run `f` against a workspace's open read-write store, opening it if cold. Test seam: the
    /// daemon reads through hosted stacks and the engine's operations instead.
    #[cfg(test)]
    pub(crate) fn with_workspace<R>(
        &self,
        target: impl Into<WorkspaceTarget>,
        f: impl FnOnce(&crate::store::Store) -> R,
    ) -> Result<R, WorkspacePoolError> {
        let entry = self.get_or_open(target)?;
        let store = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(f(&store))
    }

    /// The hosted read stacks, for the daemon's own tests and sweeps.
    #[cfg(test)]
    pub(crate) fn stacks(&self) -> &ReadStacks {
        &self.stacks
    }

    /// The signal raised after a pass that displaced artifacts; the daemon's cleanup task waits on it.
    pub(crate) fn cleanup_signal(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.cleanup)
    }

    /// Number of workspaces currently holding a warm hosted read stack. Exposed for tests: it is the
    /// quantity the warm cap bounds, and it is deliberately NOT [`Self::len`] — the two diverge on
    /// purpose.
    #[cfg(test)]
    pub(crate) fn warm_read_stacks(&self) -> usize {
        self.stacks.warm()
    }

    /// Register one relay connection against `root`, returning a guard that decrements the
    /// live-count on drop. While any guard is held, eviction (LRU + idle sweep) skips this
    /// workspace, so its shared read stack is never dropped from under an in-flight rmcp session.
    #[cfg(test)]
    pub(crate) fn begin_conn(&self, target: impl Into<WorkspaceTarget>) -> Result<ServeConnGuard, WorkspacePoolError> {
        Ok(self.register_conn(self.get_or_open(target)?))
    }

    fn register_conn(&self, entry: Arc<WorkspaceEntry>) -> ServeConnGuard {
        entry.touch();
        let slot = self.stacks.slot(entry.key());
        slot.active_conns.fetch_add(1, Ordering::AcqRel);
        ServeConnGuard { entry, slot }
    }

    /// Build (or fetch) the daemon-hosted shared read stack for `root`, opening the workspace into
    /// the pool if cold. The first caller builds it on a blocking thread and starts the
    /// workspace's single freshness warden; every later caller gets the same `Arc`. Concurrent
    /// callers all await the one build, because the slot lock is held across it.
    #[cfg(test)]
    pub(crate) async fn get_or_build_serve_state(
        self: &Arc<Self>,
        target: impl Into<WorkspaceTarget>,
        git_history: impl FnOnce(&Path) -> Option<crate::comms::git_history_ops::HostedHistory> + Send + 'static,
    ) -> anyhow::Result<crate::mcp::ServedWorkspace> {
        let (shared, _conn) = self.serve_conn(target, git_history).await?;
        Ok(shared)
    }

    /// [`Self::get_or_build_serve_state`] for a connection that will be served from the stack: the
    /// connection is registered on the entry before the slot lock is released, so no eviction or
    /// trim can drop the stack between handing it out and the session pinning it.
    pub(crate) async fn serve_conn(
        self: &Arc<Self>,
        target: impl Into<WorkspaceTarget>,
        git_history: impl FnOnce(&Path) -> Option<crate::comms::git_history_ops::HostedHistory> + Send + 'static,
    ) -> anyhow::Result<(crate::mcp::ServedWorkspace, ServeConnGuard)> {
        let target = target.into();
        let (entry, conn) = loop {
            let entry = self.get_or_open_async(&target).await.map_err(anyhow::Error::new)?;
            let conn = self.register_conn(Arc::clone(&entry));
            // Evicted between the open and the pin: open it again rather than serve a detached entry.
            if self
                .entry(entry.key())
                .is_some_and(|current| Arc::ptr_eq(&current, &entry))
            {
                break (entry, conn);
            }
        };
        let slot = self.stacks.slot(entry.key());
        let (shared, built, conn) = {
            let mut held = slot.slot.lock().await;
            // A stack built under settings an edit has since changed is dropped once this connection is
            // the only one on it; sessions still holding it keep it until they leave.
            let superseded =
                slot.digest().as_deref() != Some(crate::config::rules::read_stack_digest(&entry.config()).as_str());
            if superseded && slot.live_conns() == 1 {
                *held = None;
            }
            match held.as_ref() {
                Some(hosted) => (hosted.shared(), false, conn),
                None => {
                    let (pool, building, target_buf, slot_for_build) =
                        (Arc::clone(self), Arc::clone(&entry), target.clone(), Arc::clone(&slot));
                    let hosted = crate::comms::read_stack_gate::run_gated_build(
                        crate::comms::read_stack_gate::READ_STACK_BUILD_GATE.clone(),
                        crate::comms::read_stack_gate::READ_STACK_BUILD_GATE_WAIT,
                        move || pool.host_read_stack(&building, &slot_for_build, &target_buf, git_history),
                    )
                    .await??;
                    let shared = hosted.shared();
                    *held = Some(hosted);
                    (shared, true, conn)
                }
            }
        };
        // Only an admission can push the warm set over the cap, and the stateless HTTP front-end
        // resolves a stack on every request — so trimming on the cache-hit path would walk the pool
        // once per request to discover there is nothing to do. ~keep
        if built {
            // The build decodes the file map into transients that outlive nothing; hand them back on the next idle sweep.
            crate::allocator::request_release();
            self.trim_warm_read_stacks(entry.key());
        }
        Ok((shared, conn))
    }

    /// Open `entry`'s read side for the daemon to host: a read-only store over the file map the
    /// writer flushed, borrowing the writer's index handle, plus the workspace's config, repository,
    /// git cache and git-history index. Blocking (the store open reads the file map).
    fn host_read_stack(
        self: &Arc<Self>,
        entry: &WorkspaceEntry,
        slot: &StackSlot,
        target: &WorkspaceTarget,
        git_history: impl FnOnce(&Path) -> Option<crate::comms::git_history_ops::HostedHistory>,
    ) -> anyhow::Result<crate::mcp::HostedReadStack> {
        use anyhow::Context as _;

        let root = target.root.as_path();
        let config = entry.config();
        slot.set_digest(crate::config::rules::read_stack_digest(&config));
        let store = self.hosted_store(entry).context("open hosted read stack store")?;
        let repo = crate::git::Repo::discover(root).ok().map(Arc::new);
        let git_cache = Arc::new(
            crate::git_cache::GitCache::open_shared(
                &store.basemind_dir,
                &crate::git_history::shared_history_basemind_dir(root),
                crate::mcp::HOSTED_GIT_CACHE_MEM,
                true,
            )
            .context("open hosted git cache")?,
        );
        let history = if repo.is_some() && crate::git_history::index_enabled() {
            git_history(root)
        } else {
            None
        };
        Ok(crate::mcp::HostedReadStack::start(
            store,
            config,
            repo,
            git_cache,
            history,
            Arc::clone(self),
        ))
    }

    /// Serve from `ws` the file map the pool wrote for `target`, one publisher at a time.
    ///
    /// The read and the swap both happen inside the entry's `publish_turn`,
    /// so a publisher that read before another pass flushed cannot swap its older map in after a
    /// newer one, and a caller that finds nothing of its own to publish still waits out a publish
    /// that is in flight: when it returns, `ws` serves every file map any pass flushed before the
    /// call. `republish` swaps the map in whatever it holds (the pass changed the index), otherwise
    /// only when it differs from the served one.
    pub(crate) fn serve_written(
        self: &Arc<Self>,
        ws: &crate::engine::Workspace,
        target: impl Into<WorkspaceTarget>,
        republish: bool,
    ) -> Result<Option<Arc<crate::mcp::MapCache>>, WorkspacePoolError> {
        let entry = self.get_or_open(target.into())?;
        let _turn = entry.publish_turn();
        let store = self.hosted_store(&entry)?;
        Ok(if republish {
            ws.publish_store(store)
        } else {
            ws.publish_store_if_changed(store)
        })
    }

    /// A read-only store over `entry`'s file map whose index reads borrow the handle of the
    /// workspace's current pool entry, looked up per call (ADR-0042). The store holds no handle, so
    /// a poisoned-handle reopen or an eviction is never kept from releasing the database by a
    /// hosted stack, and a stack that outlives its entry reads the entry that replaced it.
    fn hosted_store(self: &Arc<Self>, entry: &WorkspaceEntry) -> Result<crate::store::Store, crate::store::StoreError> {
        let mut read = crate::store::Store::open_read_only_no_index_with_identity(
            &entry.root,
            crate::store::VIEW_WORKING,
            entry.identity.clone(),
        )?;
        let (pool, key) = (Arc::downgrade(self), entry.key().to_owned());
        read.index_source = Some(Arc::new(move || pool.upgrade()?.index_of(&key)));
        Ok(read)
    }

    /// Drop least-recently-used hosted read stacks until at most [`PoolConfig::warm_read_stack_cap`]
    /// stay warm, leaving every workspace's hot store entry in place. `just_built` is never a victim:
    /// the caller that paid for the build must be served from it.
    ///
    /// Non-blocking by construction: a slot whose lock is held is one being built or handed out
    /// right now, i.e. the most-recently-used, so skipping it is both cheaper and more correct than
    /// waiting for it.
    fn trim_warm_read_stacks(&self, just_built: &str) {
        let cap = self.config.warm_read_stack_cap;
        let mut warm = 0usize;
        let mut evictable = Vec::new();
        for entry in self.entries() {
            let Some(slot) = self.stacks.get(entry.key()) else {
                continue;
            };
            if !slot.warm() {
                continue;
            }
            warm += 1;
            if entry.key() != just_built && slot.live_conns() == 0 {
                evictable.push((entry.last_used(), Arc::clone(&slot)));
            }
        }
        let Some(mut over) = warm.checked_sub(cap).filter(|over| *over > 0) else {
            return;
        };
        evictable.sort_by_key(|(last_used, _)| *last_used);
        let mut shed = false;
        for (_, slot) in evictable {
            if over == 0 {
                break;
            }
            if let Ok(mut held) = slot.slot.try_lock()
                && held.take().is_some()
            {
                over -= 1;
                shed = true;
                tracing::info!(cap, "daemon: shed a warm read stack over the cap");
            }
        }
        if shed {
            crate::allocator::release_unused_memory_everywhere();
        }
    }

    /// Drop every hosted read stack, live sessions or not, and return the count dropped. For the
    /// drain: a stack holds this pool and the broker as its hosts, so one left in its slot keeps
    /// both, and every store they hold, alive past the daemon's exit from its serve loop.
    pub(crate) async fn shed_read_stacks(&self) -> usize {
        let mut dropped = 0;
        for (_, slot) in self.stacks.slots() {
            // A slot held this long is mid-build; the runtime teardown cancels that build. ~keep
            let Ok(mut held) = tokio::time::timeout(Duration::from_secs(1), slot.slot.lock()).await else {
                continue;
            };
            if held.take().is_some() {
                dropped += 1;
            }
        }
        dropped
    }

    /// Async front for the core's `get_or_open`: a hot entry is served inline, a cold one is opened
    /// on a blocking thread so the journal replay / seed clone never stalls an async worker (and
    /// the `open_lock` wait never parks one).
    async fn get_or_open_async(
        self: &Arc<Self>,
        target: impl Into<WorkspaceTarget>,
    ) -> Result<Arc<WorkspaceEntry>, WorkspacePoolError> {
        let target = target.into();
        let key = target.key().to_owned();
        if let Some(entry) = self.entry(&key) {
            EnginePool::check_identity(&entry, &target)?;
            self.refresh_config(&entry);
            return Ok(entry);
        }
        let pool = Arc::clone(self);
        let entry = tokio::task::spawn_blocking(crate::spans::carry(move || pool.get_or_open(&target)))
            .await
            .map_err(|join| {
                WorkspacePoolError::Store(crate::store::StoreError::Io {
                    path: std::path::PathBuf::new(),
                    source: std::io::Error::other(format!("workspace open task failed: {join}")),
                })
            })??;
        self.spawn_pending_rebuild(&entry);
        Ok(entry)
    }

    /// Start the full scan a freshly opened workspace owes when its index was wiped or is empty over
    /// a populated file map, detached on a scan slot: the open must not wait on a whole-tree scan. The
    /// entry's `rebuild_pending` flag makes a racing client rescan run full too, and the scan coalesces.
    /// The flag is read again once the slot is held, so a rebuild queued behind an earlier one that
    /// cleared it does not walk the tree twice.
    fn spawn_pending_rebuild(self: &Arc<Self>, entry: &Arc<WorkspaceEntry>) {
        if !entry.rebuild_pending() {
            return;
        }
        let pool = Arc::clone(self);
        let entry = Arc::clone(entry);
        let span = crate::spans::op_in_view_of("rebuild", &entry.identity.workspace, crate::store::VIEW_WORKING);
        let rebuild = move || {
            if !entry.rebuild_pending() {
                return;
            }
            let target = WorkspaceTarget {
                root: entry.root.clone(),
                identity: entry.identity.clone(),
            };
            // A rebuild is a scan like any other: whatever component it fell back from is installed
            // and re-resolved afterwards, off the request path.
            match pool.rescan(&target, None, true, false, &pool.scan_cancel()) {
                Ok(_) => pool.spawn_component_install(&target),
                Err(error) => {
                    tracing::warn!(root = %entry.root.display(), %error, "index rebuild scan failed");
                }
            }
        };
        tokio::spawn(
            crate::comms::scan_slots::on_blocking_slot(crate::comms::scan_slots::rescan_slots(), rebuild)
                .instrument(span),
        );
    }

    /// Repair a component the last scan fell back from, in the background, and re-resolve only the
    /// languages that component serves.
    ///
    /// The daemon turns background installs on ([`crate::components::wire::set_background_installs`]),
    /// so no scan it serves waits on a download: the scan records the fallback in its status sidecar,
    /// and this installs the component and re-resolves the affected files afterward. Nothing is
    /// spawned unless [`Self::owed_component`] names one the workspace's `[components]` lets `auto`
    /// install, and unless no install for this workspace is running already; the workspace's claim
    /// ends with the task, whatever it ends with, so a failed install is retried by the next scan.
    ///
    /// Two phases on two different gates. The download takes an
    /// [`install_slots`](crate::comms::scan_slots::install_slots) permit — network-bound, never the
    /// slot a scan queues for — and the refresh that follows takes a
    /// [`rescan_slots`](crate::comms::scan_slots::rescan_slots) one, as any scan does.
    pub(crate) fn spawn_component_install(self: &Arc<Self>, target: &WorkspaceTarget) {
        #[cfg(test)]
        self.install_checks.fetch_add(1, Ordering::Relaxed);
        let status = read_status_sidecar(&target.cache_dir());
        let config = self.config_for(target);
        let Some(component) = self.owed_component(target, status.as_ref(), &config) else {
            return;
        };
        if !self.begin_component_install(target.key()) {
            return;
        }
        let span = crate::spans::op_in_view_of(
            "component-install",
            &target.identity.workspace,
            crate::store::VIEW_WORKING,
        );
        let claim = InstallClaim {
            pool: Arc::clone(self),
            key: target.key().to_owned(),
        };
        let pool = Arc::clone(self);
        let target = target.clone();
        tokio::spawn(
            async move {
                let _claim = claim;
                let install = {
                    let (pool, target, component) = (Arc::clone(&pool), target.clone(), component.clone());
                    move || pool.install_component(&target, &component)
                };
                let paths = match crate::comms::scan_slots::on_blocking_slot(
                    crate::comms::scan_slots::install_slots(),
                    install,
                )
                .await
                {
                    Ok(Some(paths)) => paths,
                    Ok(None) => return,
                    Err(join) => {
                        tracing::warn!(%join, "background component install task failed");
                        return;
                    }
                };
                let refresh = {
                    let (pool, target, paths) = (Arc::clone(&pool), target, paths);
                    move || pool.refresh_languages(&target, &component, &paths)
                };
                if let Err(join) =
                    crate::comms::scan_slots::on_blocking_slot(crate::comms::scan_slots::rescan_slots(), refresh).await
                {
                    tracing::warn!(%join, "component re-resolve task failed");
                }
            }
            .instrument(span),
        );
    }

    /// The install half of [`Self::spawn_component_install`]: download and verify the component, then
    /// name the indexed files of its languages. `None` means there is nothing to re-resolve. Blocking
    /// and network-bound: only ever on an install slot.
    fn install_component(&self, target: &WorkspaceTarget, component: &str) -> Option<Vec<PathBuf>> {
        let registry = match crate::components::Registry::embedded(&crate::components::RegistryOptions::from_config()) {
            Ok(Some(registry)) => registry,
            Ok(None) => {
                tracing::warn!(
                    component,
                    "no component lock names an installable component; not installing"
                );
                return None;
            }
            Err(error) => {
                tracing::warn!(%error, component, "the component lock could not be read; not installing");
                return None;
            }
        };
        if let Err(error) = registry.install(component) {
            // The obligation stays: the next scan retries it. ~keep
            tracing::warn!(component, %error, "background component install failed");
            return None;
        }
        // Installed: the workspace owes nothing until a later pass falls back again. ~keep
        self.settle_owed(target.key());
        let paths = self.language_paths(target, component);
        if paths.is_empty() {
            tracing::info!(
                component,
                "component installed; no indexed file of its languages to re-resolve"
            );
            return None;
        }
        Some(paths)
    }

    /// The refresh half of [`Self::spawn_component_install`]: re-resolve `paths` on a scan slot. A
    /// failure is logged, never raised — this runs off the request path, with nobody to answer.
    fn refresh_languages(&self, target: &WorkspaceTarget, component: &str, paths: &[PathBuf]) {
        let cancel = self.scan_cancel();
        match self.refresh_resolution(target, paths, &cancel) {
            Ok((stats, cancelled)) => tracing::info!(
                component,
                paths = paths.len(),
                scanned = stats.scanned,
                cancelled,
                "component installed in the background; re-resolved its languages"
            ),
            Err(error) => tracing::warn!(component, %error, "re-resolve after a background install failed"),
        }
    }

    /// The absolute paths of `target`'s indexed files whose language `component` resolves: what the
    /// refresh after its install re-resolves. Joined against the ENTRY's root, not the target's: the
    /// store opened the canonical path, and the scanner strips exactly that prefix from its paths.
    fn language_paths(&self, target: &WorkspaceTarget, component: &str) -> Vec<PathBuf> {
        let languages = crate::components::wire::component_languages(component);
        if languages.is_empty() {
            return Vec::new();
        }
        let Ok(entry) = self.get_or_open(target) else {
            return Vec::new();
        };
        let _busy = entry.begin_busy();
        let store = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        language_paths(
            &entry.root,
            store
                .index
                .files
                .iter()
                .map(|(path, file)| (path, file.language.as_str())),
            languages,
        )
    }

    /// The component this workspace owes an install for, recording the one the pass just named.
    ///
    /// The status sidecar says what the last pass fell back from, and a later scoped pass of another
    /// language overwrites it without resolving the component's files, so the obligation is kept
    /// beside the workspace until an install succeeds. A config edit that stops allowing `auto` (or
    /// disables the component) drops it; the next pass that reports a fallback records it again.
    fn owed_component(
        &self,
        target: &WorkspaceTarget,
        status: Option<&StatusSidecar>,
        config: &ConfigV1,
    ) -> Option<String> {
        let mut owed = self.component_owed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(named) = install_owed(status, config) {
            owed.insert(target.key().to_owned(), named);
        }
        let component = owed.get(target.key()).cloned()?;
        if config.components.install != ComponentInstall::Auto || !config.components.allows(&component) {
            owed.remove(target.key());
            return None;
        }
        Some(component)
    }

    /// The install succeeded: the workspace owes nothing until a later pass falls back again.
    fn settle_owed(&self, key: &str) {
        self.component_owed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }

    /// The workspace's resolved config: the hot entry's snapshot, else the file on disk. A hot entry
    /// never re-reads the file here, so one decision cannot straddle an edit.
    fn config_for(&self, target: &WorkspaceTarget) -> Arc<ConfigV1> {
        if let Some(entry) = self.entry(target.key()) {
            return entry.config();
        }
        Arc::new(crate::config::load(&target.root).unwrap_or_else(|_| ConfigV1::with_defaults()))
    }

    /// Claim this workspace's one background install, `false` when one already holds it.
    fn begin_component_install(&self, key: &str) -> bool {
        self.component_installs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_owned())
    }

    /// How many scans reached [`Self::spawn_component_install`].
    #[cfg(test)]
    pub(crate) fn install_checks(&self) -> usize {
        self.install_checks.load(Ordering::Relaxed)
    }

    /// A hosted workspace's own scan of `target` (catch-up, watcher, embedding follow-up): nobody
    /// waits for it, so it yields the workspace's store to a client-waited rescan and resumes
    /// afterwards ([`EnginePool::rescan_background`]). Then the same after-scan work a socket rescan
    /// does: a component the pass fell back from is installed and re-resolved in the background.
    /// The MCP paths that scan a daemon-hosted workspace (`mcp::background`, `mcp::daemon_forward`)
    /// hold an `Arc` of this type, so this inherent method shadows the one `Deref` would find.
    pub(crate) fn hosted_rescan(
        self: &Arc<Self>,
        target: impl Into<WorkspaceTarget>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        let target = target.into();
        let cancel = self.core.scan_cancel();
        let outcome = self
            .core
            .rescan_background(&target, paths, full, embed, verify, &cancel)?;
        Ok(self.after_hosted_scan(&target, outcome))
    }

    /// A session's scan of `target` that a client waits for, stopped by `cancel` as well as the
    /// pool's drain token: the session's own request, cancelled when its client gives up on it.
    pub(crate) fn hosted_rescan_until(
        self: &Arc<Self>,
        target: impl Into<WorkspaceTarget>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
        cancel: &crate::scanner::ScanCancel,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        let target = target.into();
        let outcome = self.core.rescan_as(&target, paths, full, embed, verify, cancel)?;
        Ok(self.after_hosted_scan(&target, outcome))
    }

    /// A cancelled pass may have committed part of the tree; the install keeps its claim off a scan
    /// that did not finish, so the next completed one decides. ~keep
    fn after_hosted_scan(
        self: &Arc<Self>,
        target: &WorkspaceTarget,
        (stats, cancelled): (ScanStats, bool),
    ) -> (ScanStats, bool) {
        if !cancelled {
            self.spawn_component_install(target);
        }
        (stats, cancelled)
    }
}

/// The component a rescan must install and re-resolve, when it owes one: the last scan recorded a
/// fallback, the workspace's `[components] install` is `auto`, and `[components] disable` does not
/// name the component.
fn install_owed(status: Option<&StatusSidecar>, config: &ConfigV1) -> Option<String> {
    if config.components.install != ComponentInstall::Auto {
        return None;
    }
    let component =
        crate::components::host::component_in_reason(status?.resolution_degraded.as_ref()?.component.as_deref()?)?;
    config.components.allows(&component).then_some(component)
}

/// The absolute paths under `root` of the files whose language is in `languages`. A component with
/// no language scope selects nothing: a re-resolve cannot be aimed at it.
fn language_paths<'a>(
    root: &Path,
    files: impl Iterator<Item = (&'a RelPath, &'a str)>,
    languages: &[&str],
) -> Vec<PathBuf> {
    if languages.is_empty() {
        return Vec::new();
    }
    files
        .filter(|(_, language)| languages.contains(language))
        .map(|(path, _)| root.join(path.to_path_buf()))
        .collect()
}

/// Releases a workspace's background-install claim when the task ends, however it ends — a failed
/// install must be retried by the next scan, not remembered for the daemon's life.
struct InstallClaim {
    pool: Arc<WorkspacePool>,
    key: String,
}

impl Drop for InstallClaim {
    fn drop(&mut self) {
        self.pool
            .component_installs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key);
    }
}

#[cfg(test)]
#[path = "workspace_pool_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "workspace_pool_config_tests.rs"]
mod config_tests;
#[cfg(all(test, feature = "comms", any(unix, windows)))]
#[path = "workspace_pool_gate_tests.rs"]
mod gate_tests;
