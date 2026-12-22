//! The `Workspace` record, split out of `workspace.rs` so its fields are `pub` only with
//! `unstable-internals`: in a default build they are crate-private and the facade documents
//! accessors instead.

use super::*;

/// Heavy, workspace-level read state shared across every connection to one `(root, view)`.
///
/// Held behind an [`Arc`] on each `ServerState`. In the in-process serve/CLI
/// path exactly one `ServerState` points at a given `Workspace`, so behavior is identical to
/// when these fields lived directly on `ServerState`; a future daemon can point many connections at
/// one stack.
#[cfg(feature = "unstable-internals")]
pub struct Workspace {
    /// The opened store ([`StoreSlot`]): behind a lock a scan writes through, or, for a daemon-hosted
    /// workspace, behind an `ArcSwap` a publish replaces without waiting on any reader.
    pub(super) store: StoreSlot,
    pub root: PathBuf,
    /// The workspace and group identities the store opened under ([`Store::identity`]).
    pub identity: crate::workspace_id::StoreIdentity,
    /// In-RAM mirror of every indexed file's L1 blob.
    ///
    /// Cross-file queries (`search_symbols`, `dependents`) otherwise re-read 1 blob per file
    /// per call — for a 39k-file repo that's seconds. With the preload they're pure-RAM scans.
    /// Wrapped in `ArcSwap` so the filesystem watcher can publish a new snapshot without
    /// blocking readers. Read-path tools do `.load_full()` once at the top to take a stable
    /// `Arc<MapCache>` for the duration of the call.
    pub cache: ArcSwap<MapCache>,
    /// Discovered git repository, or `None` when serving against a non-git directory.
    /// All git-aware tools (`working_tree_status`, `recent_changes`, …) check this and
    /// return an MCP error if `None`.
    pub repo: Option<Arc<crate::git::Repo>>,
    /// The events sink of the engine this workspace opened under, set once by
    /// [`Workspace::set_events`]; `None` falls back to the process default at emit time.
    pub(super) events: std::sync::OnceLock<crate::events::Sink>,
    /// The tree this workspace's files are read through, when its index does not describe the
    /// working tree (a staged index, a commit, a host-built tree). Set by
    /// [`Workspace::with_source_tree`]; `None` reads the working tree as before.
    pub(super) source_tree: Option<Arc<dyn crate::source_tree::SourceTree>>,
    /// Sha-keyed cache for commit-files diffs, log walks, and blame results.
    pub git_cache: Arc<crate::git_cache::GitCache>,
    /// Precomputed git-history index (posting lists `path → [commit]`). `Some` only on a writable
    /// serve in a git repo with the index enabled; a read-only serve or a Fjall-lock collision
    /// leaves it `None`, and the git tools fall back to the live walk. Used by the history tools
    /// only when HEAD is an indexed tip (the freshness gate), so it never serves stale results.
    pub git_history: Option<Arc<crate::git_history::GitHistoryIndex>>,
    /// `(blob_oid, lang) -> Arc<OutlineEntry>` cache that keeps `symbol_history` fast on
    /// hot files even when the symbol's source blob shows up in many adjacent commits.
    pub(crate) outline_cache: Arc<OutlineCache>,
    /// The `[languages]` overrides of `config`, compiled on first use: the git tools and a stale
    /// re-parse detect a language per call, and the table never changes while the server runs.
    pub(super) lang_rules: std::sync::OnceLock<crate::lang_rules::LangRules>,
    /// Scanner config (include / exclude globs, eager_l2, document tier knobs, …).
    /// Held on the server so the `rescan` MCP tool can re-run a scan in-process
    /// without re-reading `basemind.toml`.
    pub config: Arc<crate::config::Config>,
    /// The pools, runtimes and memory probe of the engine this workspace opened under, set once by
    /// [`Engine::equip`](crate::engine::Engine). Absent for a workspace built without an engine, and
    /// then every read falls back to the process default (ADR-0050 decision 7).
    pub(super) pools: std::sync::OnceLock<Arc<crate::engine::pools::EnginePools>>,
    /// The host's outline caches shared between its read stacks, for a daemon-hosted workspace;
    /// `None` gives every map a cache of its own ([`Workspace::outlines`]).
    pub(super) shared_outlines: Option<Arc<crate::engine::l1_shared::SharedOutlines>>,
    /// Sum of `size_bytes` across every indexed file. Captured at boot and
    /// after each `rescan`. Feeds the corpus-baseline cost in
    /// [`crate::engine::savings::estimate_from_text`].
    pub corpus_bytes: AtomicU64,
    /// Monotonic counter bumped every time `cache` is swapped (boot, rescan, view watcher).
    /// In-memory pagination cursors embed this value as a snapshot id so a resume call
    /// against a stale generation can be detected and reported back as
    /// `cursor_invalidated = true`.
    pub(crate) cache_generation: AtomicU32,
    /// Every `symbol_id`'s places, built once per `cache_generation`
    /// ([`crate::engine::symbol_id_cache::SymbolIdCache`]): resolving one id otherwise reads every
    /// indexed outline on each call.
    pub(crate) symbol_ids: crate::engine::symbol_id_cache::SymbolIdCache,
    /// Moves with `cache_generation` when the index may have changed (rescan, view watcher, daemon
    /// refresh), but not when the map of the index the server opened is published (the boot warm,
    /// the lazy build). Lists that never come from the empty boot placeholder stamp their cursors
    /// with it — `code_search` / `docs_search` rank out of LanceDB, `code_outline` reads the map or
    /// the one blob alike — so that publish landing between two pages is not a changed index.
    pub index_generation: AtomicU32,
    /// Ranked lists of recent `code_search` / `docs_search` retrievals, keyed by query and
    /// `cache_generation`, so a later page does not rank the whole retrieval again.
    #[cfg(any(feature = "code-search", all(feature = "documents", feature = "intelligence")))]
    pub(crate) ranked: crate::engine::ranked_cache::RankedCache,
    /// The file-level import graph of the live view, kept for one `cache_generation`
    /// ([`crate::engine::import_graph::import_graph`]).
    #[cfg_attr(
        not(all(test, any(feature = "code-intel-js", feature = "code-intel-stack"))),
        allow(dead_code, reason = "the import graph's commands and arguments land in later waves")
    )]
    pub(crate) import_graph: crate::engine::import_graph::GraphCache,
    /// The whole-file-map figures of `index_status`, kept for one index generation.
    pub(crate) status_aggregates: crate::engine::ops::index_cache::AggregateCache,
    /// Per-repo scope key for LanceDB tables and `memory_by_key` Fjall keyspace.
    /// Computed once at boot. Do NOT recompute per-call.
    #[cfg_attr(
        not(feature = "memory"),
        allow(dead_code, reason = "read only by memory notes, which this build lacks")
    )]
    pub scope: String,
    /// Owner of this workspace's `individual` memory notes, which is the same at every server start
    /// ([`OpenOptions::memory_owner`]).
    #[cfg(feature = "memory")]
    pub memory_owner: String,
    /// The repo group's memory vector store (see `engine::memory::vectors`). Lazy-init on first use.
    #[cfg(all(feature = "memory", feature = "intelligence"))]
    pub(crate) memory_lance: crate::engine::lance_cell::LanceCell,
    /// Memory namespaces `(vis_byte, owner)` whose vector rows a search in this process is bringing
    /// up to date with the notes, or has.
    #[cfg(feature = "memory")]
    pub(crate) memory_backfill:
        std::sync::Mutex<ahash::AHashMap<(u8, String), crate::engine::memory::vectors::Backfill>>,
    /// Whether this process has filed the group's notes under [`Workspace::scope`]
    /// ([`Workspace::memory_index`]).
    #[cfg(feature = "memory")]
    pub(crate) memory_rescoped: AtomicBool,
    /// Shared embedding engine. Lazy-init on first embed call ([`Workspace::embedder`]).
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub embedder: std::sync::OnceLock<Arc<crate::engine::workspace_embedder::WorkspaceEmbedder>>,
    /// The retrieval stack this workspace's scans and searches run with: its own engine's, else
    /// this build's ([`crate::retrieval_wiring::backend`]). A scan that finds a host-owned vector
    /// store rewrites it, so the searches read where that scan wrote (ADR-0065).
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    pub(crate) retrieval: arc_swap::ArcSwapOption<crate::scan_retrieval::Retrieval>,
    /// The vector store the searches and scan writes go through, resolved once from the retrieval
    /// stack and the workspace's repository group.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) vector_backend: std::sync::OnceLock<Arc<dyn crate::vector_backend::VectorBackend>>,
    /// The host factory's answer for this workspace ([`crate::vector_seam`]), asked at most once:
    /// `Some` when the installed component owns its vector store, `None` when this build's does.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) host_vector: std::sync::OnceLock<Option<Arc<dyn crate::vector_backend::VectorBackend>>>,
    /// The host's reranker, when it supplied one ([`Workspace::set_reranker`]); the searches run
    /// xberg's configured cross-encoder otherwise.
    #[cfg(any(feature = "documents", feature = "code-search"))]
    pub(crate) reranker: std::sync::OnceLock<Arc<dyn crate::rerank_seam::Reranker>>,
    /// The host's budget estimate, when it supplied one ([`Workspace::set_token_estimate`]); budgets
    /// estimate bytes / 4 otherwise.
    pub(crate) token_estimate: std::sync::OnceLock<Arc<dyn crate::engine::tokens::TokenEstimate>>,
    /// Held by the one embedder load running, so the calls that arrive during it wait for it.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) embedder_loading: Mutex<()>,
    /// True while the boot-time initial scan (auto-scan of an empty index) is running. Lets a
    /// client polling `status` distinguish "index still building" from "index empty / no matches"
    /// so the build cost is not silently folded into the first query's latency.
    pub initial_scan_active: AtomicBool,
    /// Wall-clock duration of the boot-time initial scan, in milliseconds, once it completes
    /// (`0` = no initial scan happened this session, or it is still running). Surfaced on `status`
    /// as `index_build_ms` to report indexing time separately from query time.
    pub initial_scan_ms: AtomicU64,
    /// True while the boot-time in-RAM code-map preload (`MapCache::build` over the existing blobs)
    /// is still running. Deferring that build off the startup path is what lets `serve` answer the
    /// MCP `initialize`/`tools/list` handshake immediately instead of blocking on a rayon `par_iter`
    /// that can be starved for minutes by other sessions' scans. Cache-reading tools await
    /// [`wait_for_warm`](Self::wait_for_warm) while this is set (see `mcp::ServerState::await_cache_ready`).
    pub cache_warming: AtomicBool,
    /// Wall-clock duration of the boot-time cache preload, in milliseconds, once it completes
    /// (`0` = still warming or no deferred preload this session). Surfaced on `status` as `warm_ms`.
    pub(crate) cache_warm_ms: AtomicU64,
    /// Opened once when the deferred preload finishes and the full map is swapped in. Tools that read
    /// the cache wait on it (bounded by [`CACHE_WARM_WAIT_CAP`]) so a query issued during the warmup
    /// window returns COMPLETE data rather than an empty snapshot.
    pub(super) warm_gate: WarmGate,
    /// Background rescans in flight: a watcher batch, or the catch-up pass of a stack opened over a
    /// populated index ([`BootScan::CatchUp`]). Non-zero surfaces as the `Rescanning` lifecycle so a
    /// client sees "results may be a moment stale" rather than treating a mid-rescan snapshot as
    /// final. A count, not a flag: a watcher batch that ends must not clear a catch-up still running.
    /// Held through [`RescanMark`], which shares the counter rather than the workspace, so a pass
    /// that drops its mark last holds no reference once the workspace reads settled.
    pub(super) rescans_active: Arc<AtomicUsize>,
    /// Watcher batches of a daemon-hosted workspace waiting for a scan slot, merged into one pass
    /// (see [`crate::engine::scan_queue`]). `index_status` reports what waits.
    pub scan_queue: crate::engine::scan_queue::ScanQueue,
    /// True when the in-RAM code map is built ON DEMAND — at the first
    /// `await_cache_ready` barrier — instead of at construction.
    ///
    /// Set only for the one-shot CLI. A CLI process answers exactly one tool call and exits, and
    /// most tools (`repo_info`, `status`, every git tool) never read the map at all — yet
    /// [`MapCache::build`] deserializes EVERY indexed file's L1 blob, so those tools were paying
    /// seconds of whole-corpus startup for data they never touch. `serve` keeps eager/background
    /// warming: it is long-lived, so the build amortizes over the session.
    pub lazy_cache: bool,
    /// Gates the one-time on-demand build under [`lazy_cache`](Self::lazy_cache). Concurrent
    /// callers of the barrier all wait for the single build rather than racing to rebuild the map.
    pub lazy_cache_built: std::sync::OnceLock<()>,
    /// True when this serve fell back to a read-only store because another serve owns the
    /// write lock for this repo (issue #27). The single in-process writer (`Workspace::rescan`,
    /// behind the `rescan` tool) checks this and returns a clean error rather than writing
    /// without the lock.
    pub read_only: bool,
    /// True on a long-lived serve, which keeps the git-history index caught up with HEAD: a history
    /// call that finds the index behind asks for a sync. The one-shot CLI never syncs.
    pub history_catch_up: bool,
    /// True while a git-history sync this stack asked for is running, so a burst of history calls
    /// behind a moved HEAD starts one sync, not one per call.
    /// `index_status` reports it: a paged git walk that spans the end of a sync is refused,
    /// because the index orders commits differently from the live walk.
    pub history_syncing: Arc<AtomicBool>,
    /// The working-tree watcher's watch counts, which `index_status` reports. Stays empty on a host
    /// that runs no per-directory watcher.
    pub watch_health: Arc<crate::watch_health::WatchHealth>,
    /// The host's git-history sync ([`OpenOptions::history_sync`] or [`Hooks::history_sync`]).
    pub history_sync: Option<HistorySync>,
    /// Keeps the host process up while a git-history sync of this workspace runs detached. Set for a
    /// daemon-hosted workspace, whose syncs no client link waits on.
    pub work_pin: Option<WorkPin>,
    /// The git index's file list as `find_files` last read it ([`crate::engine::ops::find_files`]).
    pub(crate) tracked: std::sync::Mutex<crate::engine::ops::find_files::TrackedCache>,
}

/// Heavy, workspace-level read state shared across every connection to one `(root, view)`.
///
/// Held behind an [`Arc`] on each `ServerState`. In the in-process serve/CLI
/// path exactly one `ServerState` points at a given `Workspace`, so behavior is identical to
/// when these fields lived directly on `ServerState`; a future daemon can point many connections at
/// one stack.
#[cfg(not(feature = "unstable-internals"))]
pub struct Workspace {
    /// The opened store ([`StoreSlot`]): behind a lock a scan writes through, or, for a daemon-hosted
    /// workspace, behind an `ArcSwap` a publish replaces without waiting on any reader.
    pub(super) store: StoreSlot,
    pub(crate) root: PathBuf,
    /// The workspace and group identities the store opened under ([`Store::identity`]).
    pub(crate) identity: crate::workspace_id::StoreIdentity,
    /// In-RAM mirror of every indexed file's L1 blob.
    ///
    /// Cross-file queries (`search_symbols`, `dependents`) otherwise re-read 1 blob per file
    /// per call — for a 39k-file repo that's seconds. With the preload they're pure-RAM scans.
    /// Wrapped in `ArcSwap` so the filesystem watcher can publish a new snapshot without
    /// blocking readers. Read-path tools do `.load_full()` once at the top to take a stable
    /// `Arc<MapCache>` for the duration of the call.
    pub(crate) cache: ArcSwap<MapCache>,
    /// Discovered git repository, or `None` when serving against a non-git directory.
    /// All git-aware tools (`working_tree_status`, `recent_changes`, …) check this and
    /// return an MCP error if `None`.
    pub(crate) repo: Option<Arc<crate::git::Repo>>,
    /// The events sink of the engine this workspace opened under, set once by
    /// [`Workspace::set_events`]; `None` falls back to the process default at emit time.
    pub(super) events: std::sync::OnceLock<crate::events::Sink>,
    /// The tree this workspace's files are read through, when its index does not describe the
    /// working tree (a staged index, a commit, a host-built tree). Set by
    /// [`Workspace::with_source_tree`]; `None` reads the working tree as before.
    pub(super) source_tree: Option<Arc<dyn crate::source_tree::SourceTree>>,
    /// Sha-keyed cache for commit-files diffs, log walks, and blame results.
    pub(crate) git_cache: Arc<crate::git_cache::GitCache>,
    /// Precomputed git-history index (posting lists `path → [commit]`). `Some` only on a writable
    /// serve in a git repo with the index enabled; a read-only serve or a Fjall-lock collision
    /// leaves it `None`, and the git tools fall back to the live walk. Used by the history tools
    /// only when HEAD is an indexed tip (the freshness gate), so it never serves stale results.
    pub(crate) git_history: Option<Arc<crate::git_history::GitHistoryIndex>>,
    /// `(blob_oid, lang) -> Arc<OutlineEntry>` cache that keeps `symbol_history` fast on
    /// hot files even when the symbol's source blob shows up in many adjacent commits.
    pub(crate) outline_cache: Arc<OutlineCache>,
    /// The `[languages]` overrides of `config`, compiled on first use: the git tools and a stale
    /// re-parse detect a language per call, and the table never changes while the server runs.
    pub(super) lang_rules: std::sync::OnceLock<crate::lang_rules::LangRules>,
    /// Scanner config (include / exclude globs, eager_l2, document tier knobs, …).
    /// Held on the server so the `rescan` MCP tool can re-run a scan in-process
    /// without re-reading `basemind.toml`.
    pub(crate) config: Arc<crate::config::Config>,
    /// The pools, runtimes and memory probe of the engine this workspace opened under, set once by
    /// [`Engine::equip`](crate::engine::Engine). Absent for a workspace built without an engine, and
    /// then every read falls back to the process default (ADR-0050 decision 7).
    pub(super) pools: std::sync::OnceLock<Arc<crate::engine::pools::EnginePools>>,
    /// The host's outline caches shared between its read stacks, for a daemon-hosted workspace;
    /// `None` gives every map a cache of its own ([`Workspace::outlines`]).
    pub(super) shared_outlines: Option<Arc<crate::engine::l1_shared::SharedOutlines>>,
    /// Sum of `size_bytes` across every indexed file. Captured at boot and
    /// after each `rescan`. Feeds the corpus-baseline cost in
    /// [`crate::engine::savings::estimate_from_text`].
    pub(crate) corpus_bytes: AtomicU64,
    /// Monotonic counter bumped every time `cache` is swapped (boot, rescan, view watcher).
    /// In-memory pagination cursors embed this value as a snapshot id so a resume call
    /// against a stale generation can be detected and reported back as
    /// `cursor_invalidated = true`.
    pub(crate) cache_generation: AtomicU32,
    /// Every `symbol_id`'s places, built once per `cache_generation`
    /// ([`crate::engine::symbol_id_cache::SymbolIdCache`]): resolving one id otherwise reads every
    /// indexed outline on each call.
    pub(crate) symbol_ids: crate::engine::symbol_id_cache::SymbolIdCache,
    /// Moves with `cache_generation` when the index may have changed (rescan, view watcher, daemon
    /// refresh), but not when the map of the index the server opened is published (the boot warm,
    /// the lazy build). Lists that never come from the empty boot placeholder stamp their cursors
    /// with it — `code_search` / `docs_search` rank out of LanceDB, `code_outline` reads the map or
    /// the one blob alike — so that publish landing between two pages is not a changed index.
    pub(crate) index_generation: AtomicU32,
    /// Ranked lists of recent `code_search` / `docs_search` retrievals, keyed by query and
    /// `cache_generation`, so a later page does not rank the whole retrieval again.
    #[cfg(any(feature = "code-search", all(feature = "documents", feature = "intelligence")))]
    pub(crate) ranked: crate::engine::ranked_cache::RankedCache,
    /// The file-level import graph of the live view, kept for one `cache_generation`
    /// ([`crate::engine::import_graph::import_graph`]).
    #[cfg_attr(
        not(all(test, any(feature = "code-intel-js", feature = "code-intel-stack"))),
        allow(dead_code, reason = "the import graph's commands and arguments land in later waves")
    )]
    pub(crate) import_graph: crate::engine::import_graph::GraphCache,
    /// The whole-file-map figures of `index_status`, kept for one index generation.
    pub(crate) status_aggregates: crate::engine::ops::index_cache::AggregateCache,
    /// Per-repo scope key for LanceDB tables and `memory_by_key` Fjall keyspace.
    /// Computed once at boot. Do NOT recompute per-call.
    #[cfg_attr(
        not(feature = "memory"),
        allow(dead_code, reason = "read only by memory notes, which this build lacks")
    )]
    pub(crate) scope: String,
    /// Owner of this workspace's `individual` memory notes, which is the same at every server start
    /// ([`OpenOptions::memory_owner`]).
    #[cfg(feature = "memory")]
    pub(crate) memory_owner: String,
    /// The repo group's memory vector store (see `engine::memory::vectors`). Lazy-init on first use.
    #[cfg(all(feature = "memory", feature = "intelligence"))]
    pub(crate) memory_lance: crate::engine::lance_cell::LanceCell,
    /// Memory namespaces `(vis_byte, owner)` whose vector rows a search in this process is bringing
    /// up to date with the notes, or has.
    #[cfg(feature = "memory")]
    pub(crate) memory_backfill:
        std::sync::Mutex<ahash::AHashMap<(u8, String), crate::engine::memory::vectors::Backfill>>,
    /// Whether this process has filed the group's notes under [`Workspace::scope`]
    /// ([`Workspace::memory_index`]).
    #[cfg(feature = "memory")]
    pub(crate) memory_rescoped: AtomicBool,
    /// Shared embedding engine. Lazy-init on first embed call ([`Workspace::embedder`]).
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) embedder: std::sync::OnceLock<Arc<crate::engine::workspace_embedder::WorkspaceEmbedder>>,
    /// The retrieval stack this workspace's scans and searches run with: its own engine's, else
    /// this build's ([`crate::retrieval_wiring::backend`]). A scan that finds a host-owned vector
    /// store rewrites it, so the searches read where that scan wrote (ADR-0065).
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    pub(crate) retrieval: arc_swap::ArcSwapOption<crate::scan_retrieval::Retrieval>,
    /// The vector store the searches and scan writes go through, resolved once from the retrieval
    /// stack and the workspace's repository group.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) vector_backend: std::sync::OnceLock<Arc<dyn crate::vector_backend::VectorBackend>>,
    /// The host factory's answer for this workspace ([`crate::vector_seam`]), asked at most once:
    /// `Some` when the installed component owns its vector store, `None` when this build's does.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) host_vector: std::sync::OnceLock<Option<Arc<dyn crate::vector_backend::VectorBackend>>>,
    /// The host's reranker, when it supplied one ([`Workspace::set_reranker`]); the searches run
    /// xberg's configured cross-encoder otherwise.
    #[cfg(any(feature = "documents", feature = "code-search"))]
    pub(crate) reranker: std::sync::OnceLock<Arc<dyn crate::rerank_seam::Reranker>>,
    /// The host's budget estimate, when it supplied one ([`Workspace::set_token_estimate`]); budgets
    /// estimate bytes / 4 otherwise.
    pub(crate) token_estimate: std::sync::OnceLock<Arc<dyn crate::engine::tokens::TokenEstimate>>,
    /// Held by the one embedder load running, so the calls that arrive during it wait for it.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) embedder_loading: Mutex<()>,
    /// True while the boot-time initial scan (auto-scan of an empty index) is running. Lets a
    /// client polling `status` distinguish "index still building" from "index empty / no matches"
    /// so the build cost is not silently folded into the first query's latency.
    pub(crate) initial_scan_active: AtomicBool,
    /// Wall-clock duration of the boot-time initial scan, in milliseconds, once it completes
    /// (`0` = no initial scan happened this session, or it is still running). Surfaced on `status`
    /// as `index_build_ms` to report indexing time separately from query time.
    pub(crate) initial_scan_ms: AtomicU64,
    /// True while the boot-time in-RAM code-map preload (`MapCache::build` over the existing blobs)
    /// is still running. Deferring that build off the startup path is what lets `serve` answer the
    /// MCP `initialize`/`tools/list` handshake immediately instead of blocking on a rayon `par_iter`
    /// that can be starved for minutes by other sessions' scans. Cache-reading tools await
    /// [`wait_for_warm`](Self::wait_for_warm) while this is set (see `mcp::ServerState::await_cache_ready`).
    pub(crate) cache_warming: AtomicBool,
    /// Wall-clock duration of the boot-time cache preload, in milliseconds, once it completes
    /// (`0` = still warming or no deferred preload this session). Surfaced on `status` as `warm_ms`.
    pub(crate) cache_warm_ms: AtomicU64,
    /// Opened once when the deferred preload finishes and the full map is swapped in. Tools that read
    /// the cache wait on it (bounded by [`CACHE_WARM_WAIT_CAP`]) so a query issued during the warmup
    /// window returns COMPLETE data rather than an empty snapshot.
    pub(super) warm_gate: WarmGate,
    /// Background rescans in flight: a watcher batch, or the catch-up pass of a stack opened over a
    /// populated index ([`BootScan::CatchUp`]). Non-zero surfaces as the `Rescanning` lifecycle so a
    /// client sees "results may be a moment stale" rather than treating a mid-rescan snapshot as
    /// final. A count, not a flag: a watcher batch that ends must not clear a catch-up still running.
    /// Held through [`RescanMark`], which shares the counter rather than the workspace, so a pass
    /// that drops its mark last holds no reference once the workspace reads settled.
    pub(super) rescans_active: Arc<AtomicUsize>,
    /// Watcher batches of a daemon-hosted workspace waiting for a scan slot, merged into one pass
    /// (see [`crate::engine::scan_queue`]). `index_status` reports what waits.
    pub(crate) scan_queue: crate::engine::scan_queue::ScanQueue,
    /// True when the in-RAM code map is built ON DEMAND — at the first
    /// `await_cache_ready` barrier — instead of at construction.
    ///
    /// Set only for the one-shot CLI. A CLI process answers exactly one tool call and exits, and
    /// most tools (`repo_info`, `status`, every git tool) never read the map at all — yet
    /// [`MapCache::build`] deserializes EVERY indexed file's L1 blob, so those tools were paying
    /// seconds of whole-corpus startup for data they never touch. `serve` keeps eager/background
    /// warming: it is long-lived, so the build amortizes over the session.
    pub(crate) lazy_cache: bool,
    /// Gates the one-time on-demand build under [`lazy_cache`](Self::lazy_cache). Concurrent
    /// callers of the barrier all wait for the single build rather than racing to rebuild the map.
    pub(crate) lazy_cache_built: std::sync::OnceLock<()>,
    /// True when this serve fell back to a read-only store because another serve owns the
    /// write lock for this repo (issue #27). The single in-process writer (`Workspace::rescan`,
    /// behind the `rescan` tool) checks this and returns a clean error rather than writing
    /// without the lock.
    pub(crate) read_only: bool,
    /// True on a long-lived serve, which keeps the git-history index caught up with HEAD: a history
    /// call that finds the index behind asks for a sync. The one-shot CLI never syncs.
    pub(crate) history_catch_up: bool,
    /// True while a git-history sync this stack asked for is running, so a burst of history calls
    /// behind a moved HEAD starts one sync, not one per call.
    /// `index_status` reports it: a paged git walk that spans the end of a sync is refused,
    /// because the index orders commits differently from the live walk.
    pub(crate) history_syncing: Arc<AtomicBool>,
    /// The working-tree watcher's watch counts, which `index_status` reports. Stays empty on a host
    /// that runs no per-directory watcher.
    pub(crate) watch_health: Arc<crate::watch_health::WatchHealth>,
    /// The host's git-history sync ([`OpenOptions::history_sync`] or [`Hooks::history_sync`]).
    pub(crate) history_sync: Option<HistorySync>,
    /// Keeps the host process up while a git-history sync of this workspace runs detached. Set for a
    /// daemon-hosted workspace, whose syncs no client link waits on.
    pub(crate) work_pin: Option<WorkPin>,
    /// The git index's file list as `find_files` last read it ([`crate::engine::ops::find_files`]).
    pub(crate) tracked: std::sync::Mutex<crate::engine::ops::find_files::TrackedCache>,
}
