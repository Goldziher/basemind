//! The synchronous engine: one `Workspace` per served `(root, view)`, the caches it reads
//! through, and its operations, each failing with an [`EngineError`]. Nothing here names rmcp, clap
//! or tokio types (ADR-0039); the MCP adapter and the CLI reach it from the `basemind` crate.

pub mod api;
pub mod budget;
mod builder;
#[cfg(test)]
mod builder_tests;
pub mod by_path;
pub mod call_control;
pub mod changed;
mod code_search;
pub mod content_pools;
pub mod cursor;
pub mod definition;
pub mod error;
pub mod error_kind;
pub mod files;
pub mod filters;
pub mod freshness;
pub mod git;
pub mod grep_text;
mod handle;
mod identity;
#[cfg_attr(
    not(all(test, any(feature = "code-intel-js", feature = "code-intel-stack"))),
    allow(dead_code, reason = "the import graph's commands and arguments land in later waves")
)]
pub mod import_graph;
#[cfg(test)]
mod index_view_tests;
pub mod l1_cache;
pub mod l1_shared;
#[cfg(all(feature = "memory", feature = "intelligence"))]
pub mod lance_cell;
pub mod manifests;
pub mod map_cache;
#[cfg(feature = "memory")]
pub mod memory;
pub mod migration_history;
pub mod migration_rules;
mod name_index;
#[cfg(feature = "code-search")]
pub(crate) mod near;
pub mod ops;
pub mod outline_cache;
pub mod paged_map;
pub mod paging;
pub mod pick;
pub(crate) mod pools;
pub mod positions;
pub mod ranges;
pub mod ranked;
#[cfg(any(feature = "code-search", all(feature = "documents", feature = "intelligence")))]
pub mod ranked_cache;
pub mod redaction;
pub mod refs;
mod retrieval;
pub(crate) mod rev_source;
pub mod savings;
pub mod scan;
pub mod scan_preempt;
pub mod scan_queue;
mod scan_revision;
pub mod scope;
pub(crate) mod skip_reason;
pub mod stale;
pub(crate) mod symbol_id_cache;
pub mod telemetry;
pub mod term_index;
mod term_index_disk;
pub mod timing;
pub mod tokens;
pub mod tool_args;
pub mod tool_names;
pub mod types;
#[cfg(all(
    test,
    feature = "memory",
    feature = "documents",
    feature = "code-search",
    feature = "intelligence"
))]
#[path = "vector_backend_tests.rs"]
mod vector_backend_tests;
pub mod workspace;
#[cfg(any(
    feature = "memory",
    feature = "code-search",
    all(feature = "documents", feature = "intelligence")
))]
pub mod workspace_embedder;
mod workspace_open;
#[cfg(test)]
mod workspace_open_tests;
pub mod workspace_pool;
pub mod workspace_target;

pub use crate::config::engine::EngineConfig;
pub use crate::data_root::DataRoot;
pub use builder::EngineBuilder;
pub use call_control::{CallControl, CancelToken};
pub use error::{BUSY_DATA, EngineError};
pub use handle::Engine;
pub use map_cache::MapCache;
pub use workspace::{Lifecycle, Workspace};
