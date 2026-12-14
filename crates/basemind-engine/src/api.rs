//! The supported surface of the engine: what a program that embeds `basemind-engine` may depend on.
//!
//! Every other top-level module of the crate is an internal: crate-private unless the
//! `unstable-internals` feature is on, hidden from the documentation and the semver checks, and
//! carrying no compatibility promise.
//!
//! # Embedding the engine
//!
//! 1. Install the process-wide configuration once with [`Engine::new`](crate::engine::Engine::new), over an [`EngineConfig`](crate::config::engine::EngineConfig) that
//!    names the [`DataRoot`](crate::data_root::DataRoot) the caches live under. [`EngineBuilder`](crate::engine::EngineBuilder) builds a self-contained engine
//!    instead, and its `scan_threads`, `embed_threads`, `extract_threads` and
//!    `store_blocking_threads` size the pools that engine owns; without one the process's lazy
//!    defaults apply (ADR-0050 decision 7).
//! 2. Scan a repository into a [`Store`](crate::store::Store) with [`scan`](crate::scanner::scan), from a [`ScanSource`](crate::scanner::ScanSource), with the [`Retrieval`](crate::scan_retrieval::Retrieval)
//!    backend the build provides ([`self::retrieval_wiring::backend`]).
//! 3. Open a [`Workspace`](crate::engine::Workspace) over the store and the repository root.
//! 4. Ask it questions: build a [`Request`](crate::engine::api::Request) (an operation's name and its parameters, or the
//!    parameter types of [`types`](crate::engine::types) passed to the matching `Workspace` method) and run it with
//!    [`Workspace::call`](crate::engine::Workspace::call), which answers a [`Response`](crate::engine::api::Response) or an [`EngineError`](crate::engine::EngineError) that
//!    [`ErrorKind`](crate::engine::error_kind::ErrorKind) classifies.
//!
//! `crates/engine-embed` in the repository is this recipe as a program that CI builds and runs.
//!
//! The scan and the operations are synchronous: they block the calling thread and name no async
//! runtime. A host that serves them from an async runtime runs them on a blocking thread.

#![warn(missing_docs)]

pub use crate::config::Config;
pub use crate::config::engine::EngineConfig;
pub use crate::data_root::DataRoot;
pub use crate::engine::api::{CallControl, Request, Response};
pub use crate::engine::error_kind::ErrorKind;
pub use crate::engine::tokens::{BytesPerFour, TokenEstimate};
pub use crate::engine::workspace::{
    BootScan, ConfigSource, HistorySync, Hooks, MemoryOwner, OpenOptions, WorkspaceSpec,
};
pub use crate::engine::{Engine, EngineBuilder, EngineError, Workspace, types};
pub use crate::events::{DegradedFileReason, EngineEvent, EngineEvents, ScanPhaseState, clear_events, set_events};
pub use crate::git::{BlameOpts, GitError, TreeEntry};
pub use crate::git_cache::{CacheError, GitCache};
pub use crate::index::IndexError;
pub use crate::memory_probe::{MemoryProbe, SysresProbe};
pub use crate::path::RelPath;
pub use crate::pool_config::PoolConfig;
#[cfg(any(feature = "documents", feature = "code-search"))]
pub use crate::rerank_seam::{NoReranker, RerankControl, Reranker};
pub use crate::retrieval_wiring;
pub use crate::scan_retrieval::Retrieval;
#[cfg(feature = "intelligence")]
pub use crate::scan_retrieval::RetrievalError;
#[cfg(feature = "code-search")]
pub use crate::scan_retrieval::{Embedder, EmbedderSpec};
pub use crate::scanner::{EmbedMode, ScanCancel, ScanError, ScanReport, ScanSource, scan, scan_with_cancel};
pub use crate::source_tree::{
    GitTreeSource, MemTreeSource, SourceEntry, SourceError, SourceTree, StagedTree, WorkTreeSource,
};
pub use crate::store::{LockHolder, SharedLock, Store, StoreError, VIEW_WORKING};
#[cfg(feature = "test-support")]
pub use crate::store_blob_backend::MemoryBlobStore;
pub use crate::store_blob_backend::{
    BlobEntry, BlobItem, BlobStore, BlobStray, BlobStrayKind, BlobTier, FsBlobStore, SharedBlobStore,
};
pub use crate::store_layout::{PartialScan, ScanHealth};
pub use crate::store_lock::LockMeta;
pub use crate::store_lock_backend::{FlockLock, WorkspaceLock, WorkspaceLockGuard};
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
pub use crate::vector_backend::{
    Collection, Filter, ModelId, RowBatch, RowKey, VectorBackend, VectorCapabilities, VectorHit, VectorNamespace,
    VectorRow,
};
pub use crate::workspace_id::{GroupId, StoreIdentity, WorkspaceId};

#[cfg(all(test, feature = "memory", not(any(feature = "documents", feature = "code-search"))))]
mod memory_only {
    /// A `memory`-only build still exports the trait `Retrieval::backend` takes: a host implementing
    /// it must be able to name it. This fails to compile if the facade gate forgets `memory`.
    #[test]
    fn the_vector_backend_trait_is_exported() {
        fn exported<T: ?Sized>() {}
        exported::<dyn crate::api::VectorBackend>();
        exported::<crate::api::VectorNamespace>();
    }
}
