//! The basemind engine: the code map, git history, document and memory indexes, the scan pipeline
//! and the synchronous [`api::Workspace`] operations over them. It names neither rmcp nor clap
//! (ADR-0039); the `basemind` crate puts the CLI, the MCP adapter and the daemon on top.
//!
//! The supported surface is [`api`]. Every other top-level module is an internal that the `basemind`
//! crate and the tools around it use: it is crate-private (and hidden from the documentation and the
//! semver checks) unless the `unstable-internals` feature is on, and carries no compatibility
//! promise.

#![allow(missing_docs)]
// Module docs name the crate-private items they describe; the links serve readers of the source, and
// the published docs render them as plain text.
#![allow(rustdoc::private_intra_doc_links)]
// Without `unstable-internals` the internal modules are crate-private: their `pub use` lines exist
// for the `basemind` crate to reach an item, so nothing inside the engine reads them.
#![cfg_attr(not(feature = "unstable-internals"), allow(unused_imports))]
// Same reason: an internal item the `basemind` crate uses has no reader inside the engine, so a
// default (facade-only) build would report it as dead code.
#![cfg_attr(not(feature = "unstable-internals"), allow(dead_code))]

/// Declare an internal module: public (and documented) only with `unstable-internals`, crate-private
/// otherwise. The `basemind` crate enables the feature; an embedder sees only [`api`].
macro_rules! internal_module {
    ($(#[$meta:meta])* $vis:vis mod $name:ident;) => {
        #[cfg(feature = "unstable-internals")]
        $(#[$meta])*
        pub mod $name;
        #[cfg(not(feature = "unstable-internals"))]
        $(#[$meta])*
        pub(crate) mod $name;
    };
}

/// Declare an inherent method that is `pub` only with `unstable-internals` and crate-private
/// otherwise: the supported facade never names a type it does not export, while the seams the
/// `basemind` crate reaches keep their shape under the feature.
macro_rules! internal_method {
    (
        $(#[$meta:meta])*
        fn $name:ident($($params:tt)*) $(-> $ret:ty)? $body:block
    ) => {
        #[cfg(feature = "unstable-internals")]
        $(#[$meta])*
        pub fn $name($($params)*) $(-> $ret)? $body

        #[cfg(not(feature = "unstable-internals"))]
        $(#[$meta])*
        pub(crate) fn $name($($params)*) $(-> $ret)? $body
    };
}

internal_module!(
    pub mod alloc_tag;
);
internal_module!(
    pub mod allocator;
);
internal_module!(
    pub mod cache_activity;
);
/// The supported surface of the engine: what an embedder may depend on.
pub mod api;
internal_module!(
    pub mod backpressure;
);
internal_module!(
    pub mod footprint_floor;
);
internal_module!(
    pub mod blob_gc_gate;
);
internal_module!(
    pub mod boot_identity;
);
internal_module!(
    pub mod call_control;
);
internal_module!(
    #[cfg(feature = "code-search")]
    pub mod chunk;
);
internal_module!(
    /// The scan pipeline's one chunked-drive primitive: a serial loop over weight-bounded chunks with
    /// a parallel interior, so no phase holds an O(corpus) set of per-file results live.
    pub mod chunk_drive;
);
internal_module!(
    pub mod chunk_stamp;
);
internal_module!(
    pub mod config;
);
internal_module!(
    /// Single-owner daemon lock + pidfile + the machine-wide, kind-tagged live-daemon registry and
    /// ceiling, shared by every daemon family.
    pub mod daemon_lock;
);
internal_module!(
    pub mod data_root;
);
internal_module!(
    pub mod deps_docs;
);
internal_module!(
    pub mod disk_space;
);
/// The byte budget on document extractions in flight, so concurrent large documents cannot add up.
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub(crate) mod doc_budget;
internal_module!(
    /// The `keywords` and `entity` filter rules of `docs_search`, ungated so both document search
    /// lanes refuse a filter that can never match instead of answering an empty page (ADR-0064).
    pub mod docs_filter;
);
internal_module!(
    /// The `format` family of a MIME type: one mapping both document search lanes filter on, so a
    /// `slim` core's keyword lane accepts the same formats the LanceDB engine does (ADR-0064).
    pub mod docs_mime;
);
internal_module!(
    /// The shapes a document search answers with. Ungated: a `slim` core that ranks stored chunks by
    /// keyword returns the same response the document tier's engine does (ADR-0064).
    pub mod docs_types;
);
internal_module!(
    pub mod drift;
);
internal_module!(
    /// Where the vector stores live: one directory per (group, model, dimension), as pure path
    /// arithmetic, so a build without the in-core store still names the directories a `semantic`
    /// component is handed (ADR-0064). It names a model through the preset table, so it rides the
    /// feature that carries it.
    #[cfg(feature = "embed-presets")]
    pub mod lance_layout;
);
internal_module!(
    /// The embedding preset table — model identity, dimension and query prefix — without ONNX
    /// Runtime, so a build that embeds through the `semantic` component still names the space it
    /// writes rows under (ADR-0064).
    #[cfg(feature = "embed-presets")]
    pub mod embed_presets;
);
internal_module!(
    /// A vector backend that runs in process with no model file and no network: the static tier
    /// (feature hashing today), whose identity is part of the model key.
    pub mod static_tier;
);
internal_module!(
    /// The embedding seam: one interface the core's in-process embedder and a `semantic` component
    /// both implement, so a batch can be vectorised out of process without the caller knowing which
    /// side ran it (ADR-0063, #857). Not gated: a build without the embedding stack still carries
    /// the seam and the store's field for it, and the host factory answers only when a component is
    /// installed (ADR-0064 slice 3).
    pub mod embed_seam;
);
internal_module!(
    /// The named-entity recognition seam: a factory keyed by the workspace root, so a `semantic`
    /// component's ONNX backend can extract entities without the core linking `documents-ner`
    /// (#854). Not gated: every build carries the seam.
    pub mod ner_seam;
);
internal_module!(
    pub mod embed_observer;
);
internal_module!(
    /// The tokenizer seam: a factory keyed by the workspace root (or none for a process-wide
    /// caller), so a `semantic` component's o200k counter can answer without the core linking
    /// `tokenizer` (#854). Not gated: every build carries the seam.
    pub mod token_seam;
);
internal_module!(
    pub mod embed_progress;
);
internal_module!(
    #[cfg(feature = "intelligence")]
    pub mod embeddings;
);
internal_module!(
    pub mod engine;
);
pub mod events;
internal_module!(
    pub mod extract;
);
internal_module!(
    pub mod gc_scheduler;
);
internal_module!(
    pub mod git;
);
internal_module!(
    /// Bounded quotes of caller-supplied values for answers: the first characters, an ellipsis and
    /// the real length, so a refusal never costs as much as a stray pasted argument (#893).
    pub mod quote;
);

internal_module!(
    pub mod git_cache;
);
internal_module!(
    pub mod git_cache_disk;
);
internal_module!(
    pub mod git_history;
);
internal_module!(
    pub mod grammar_pins;
);
internal_module!(
    pub mod hashing;
);
internal_module!(
    pub mod index;
);
internal_module!(
    pub mod index_archive;
);
internal_module!(
    pub mod index_provenance;
);
internal_module!(
    /// Code-intelligence tier: scope/import-resolved navigation. Gated per-language on the
    /// engine that backs it (`code-intel-js` = oxc). See `src/extract/locals.rs` for the
    /// grammar-native intra-file layer that needs no feature flag.
    pub mod intel;
);
internal_module!(
    /// The row and hit types the retrieval lanes share with a host's vector backend (ADR-0064):
    /// plain data, so a `memory` or `code-search` build without the in-core store still names them.
    pub mod lance_rows;
);
internal_module!(
    #[cfg(feature = "intelligence")]
    pub mod lance;
);
internal_module!(
    pub mod lane_gate;
);
internal_module!(
    pub mod lang;
);
internal_module!(
    pub mod lang_grammars;
);
internal_module!(
    pub mod lang_rules;
);
internal_module!(
    pub mod memory_probe;
);
internal_module!(
    pub mod model_cache;
);
internal_module!(
    pub mod models;
);
internal_module!(
    pub mod once_map;
);
internal_module!(
    pub mod path;
);
internal_module!(
    pub mod path_filter;
);
internal_module!(
    pub mod permit_gate;
);
internal_module!(
    pub mod pool_config;
);
internal_module!(
    pub mod process_start;
);
internal_module!(
    pub mod query;
);
internal_module!(
    pub mod registry;
);
/// The retrieval backend the build provides: a documented seam of [`api`].
pub mod retrieval_wiring;
internal_module!(
    pub mod scan_evidence;
);
internal_module!(
    pub mod scan_evidence_hosts;
);
internal_module!(
    pub mod scan_phase_peaks;
);
internal_module!(
    pub mod scan_retrieval;
);
internal_module!(
    pub mod scanner;
);
internal_module!(
    pub mod scanner_candidates;
);
internal_module!(
    pub mod scanner_cap;
);
internal_module!(
    pub mod scanner_checkout;
);
internal_module!(
    #[cfg(feature = "code-search")]
    pub mod scanner_code;
);
internal_module!(
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    pub mod scanner_docs;
);
internal_module!(
    /// Which files the document tier admits, without the tier: the MIME / extension tables, the
    /// admission gate and the settled-entry test, shared by the `documents` lane and the ungated
    /// component lane (ADR-0064, #855).
    pub mod scanner_docs_admission;
);
internal_module!(
    /// The document pass a `slim` core runs when a `documents` component is installed: the helper
    /// answers the chunks and enrichment, and the core stores them without the extraction or vector
    /// stack (ADR-0064, #855).
    pub mod scanner_docs_component;
);
internal_module!(
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    pub mod scanner_docs_lane;
);
internal_module!(
    pub mod scanner_drive;
);
internal_module!(
    pub mod scanner_embed_state;
);
internal_module!(
    pub mod scanner_embed_settle;
);
internal_module!(
    pub mod scanner_events;
);
internal_module!(
    pub mod scanner_file;
);
internal_module!(
    pub mod scanner_filter;
);
internal_module!(
    pub mod scanner_flush;
);
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub(crate) mod scanner_gate;
internal_module!(
    pub mod scanner_hold;
);
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub(crate) mod scanner_resolve_scope;
internal_module!(
    pub mod scanner_incremental;
);
internal_module!(
    pub mod scanner_index_batch;
);
internal_module!(
    pub mod scanner_integrity;
);
internal_module!(
    pub mod scanner_lanes;
);
internal_module!(
    pub mod scanner_lines;
);
internal_module!(
    pub mod scanner_named;
);
internal_module!(
    pub mod scanner_policy;
);
internal_module!(
    pub mod scanner_read;
);
internal_module!(
    pub mod scanner_seed;
);
internal_module!(
    pub mod scanner_sink;
);
mod scanner_source;
mod scanner_stamp;
internal_module!(
    #[cfg(feature = "intelligence")]
    pub mod scanner_vectors;
);
internal_module!(
    pub mod search;
);
internal_module!(
    pub mod source_text;
);
internal_module!(
    pub mod source_tree;
);
internal_module!(
    pub mod spans;
);
internal_module!(
    pub mod store;
);
internal_module!(
    pub mod store_blob;
);
internal_module!(
    pub mod store_blob_backend;
);
internal_module!(
    pub mod store_blob_codec;
);
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub(crate) mod store_blob_complete;
internal_module!(
    pub mod store_blob_forget;
);
internal_module!(
    pub mod store_blob_layout;
);
internal_module!(
    pub mod fs_call_stats;
);
internal_module!(
    pub mod store_blob_presence;
);
internal_module!(
    pub mod store_blob_read;
);
internal_module!(
    pub mod store_cache_admin;
);
internal_module!(
    pub mod store_doc_tombstone;
);
internal_module!(
    pub mod store_gc;
);
internal_module!(
    pub mod store_gc_budget;
);
internal_module!(
    pub mod store_gc_groups;
);
internal_module!(
    pub mod store_gc_legacy_views;
);
internal_module!(
    pub mod store_gc_live;
);
internal_module!(
    pub mod store_gc_namespaces;
);
internal_module!(
    pub mod store_gc_protect;
);
internal_module!(
    pub mod store_gc_workspace;
);
internal_module!(
    pub mod store_gc_workspace_cap;
);
internal_module!(
    pub mod store_group_live;
);
internal_module!(
    pub mod store_group_sweep;
);
internal_module!(
    pub mod store_hash_refs;
);
internal_module!(
    pub mod store_key_order;
);
internal_module!(
    pub mod store_layout;
);
internal_module!(
    pub mod store_lock;
);
internal_module!(
    pub mod store_lock_backend;
);
internal_module!(
    pub mod store_pending;
);
internal_module!(
    pub mod store_seed;
);
pub(crate) mod store_status_resolution;
internal_module!(
    pub mod sysres;
);
internal_module!(
    pub mod textmatch;
);
internal_module!(
    pub mod thread_pool;
);
internal_module!(
    pub mod upgrade_plan;
);
internal_module!(
    /// The vector backend a host installs (ADR-0065): a factory keyed by the workspace root and its
    /// repository group, so an installed component can serve the datasets without the engine naming
    /// it or computing the namespace the host owns.
    #[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
    pub mod vector_seam;
);
internal_module!(
    /// The reranker a host installs (ADR-0064): a factory keyed by the workspace root and the
    /// preset a search configured, so a `semantic` component's cross-encoder can serve the stage
    /// without the core linking one.
    #[cfg(any(feature = "documents", feature = "code-search", feature = "intelligence"))]
    pub mod rerank_seam;
);
internal_module!(
    #[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
    pub mod vector_backend;
);
internal_module!(
    #[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
    pub mod vector_backend_memory;
);
internal_module!(
    pub mod version;
);
internal_module!(
    pub mod watch_health;
);
internal_module!(
    pub mod wire;
);
#[cfg(feature = "documents")]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub(crate) mod worker_footprint;
internal_module!(
    pub mod workspace_id;
);
pub use config::Config;

internal_module!(
    /// Test-only helpers exposed from the library so integration tests can mint cursors
    /// without re-implementing the base64url + msgpack encoding. Not part of the stable API.
    pub mod testing;
);
