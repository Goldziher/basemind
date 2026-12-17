//! The traits through which the scan reaches the document and vector stack (ADR-0023 rule 1): an
//! `Embedder` for code chunks, a `VectorStore` the chunk rows are written to, and a
//! `DocumentSink` that extracts, embeds and stores documents. The scan names no LanceDB, embedding
//! or extraction type; the implementations live in the retrieval modules and are bound once per
//! `Filters`, so a scan resolves them once, never per file.
//!
//! The traits are synchronous and carry no runtime type: whatever the retrieval side runs on (its
//! own tokio runtime) stays behind them.
//!
//! The scan takes the implementations as a [`Retrieval`] argument: the engine layer binds this
//! build's (`crate::retrieval_wiring::backend`), so no core module picks one. A build without
//! `documents` or `code-search` has no retrieval stack, and its `Retrieval` carries nothing.

#[cfg(feature = "documents")]
use std::path::Path;

#[cfg(any(feature = "documents", feature = "code-search"))]
use crate::config::Config;
#[cfg(feature = "documents")]
use crate::config::DocumentsConfig;
#[cfg(feature = "code-search")]
use crate::config::OnnxProvider;
#[cfg(feature = "documents")]
use crate::scanner::{EmbedMode, FileResult};
#[cfg(feature = "code-search")]
use crate::scanner_code::PendingCodeBatch;
#[cfg(feature = "documents")]
use crate::scanner_filter::Filters;
#[cfg(any(feature = "documents", feature = "code-search"))]
use crate::store::Store;

/// A failure of the retrieval side, told apart by what the caller can do about it. The scan only
/// logs it; a host that embeds the engine reads [`RetrievalError::retryable`] to decide whether to
/// call again. A wrapped cause keeps its whole chain in its message, so log the error with `%`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RetrievalError {
    /// The model cannot be had: not cached and offline, or an unknown preset. Retrying the same
    /// call does not help.
    #[error("model unavailable: {0}")]
    ModelUnavailable(String),
    /// The model was found but failed to load.
    #[error("model failed to load: {0}")]
    ModelLoad(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The caller handed over text the model cannot embed (an empty string, or a batch holding
    /// one): the same call can never succeed.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// A model call failed or timed out; the same call can succeed later.
    #[error("embedding failed: {0}")]
    Embed(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The vector store failed.
    #[error("vector store: {0}")]
    Store(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A runtime the retrieval side needs could not be built (thread exhaustion). Retrying the same
    /// call does not help.
    #[error("runtime unavailable: {0}")]
    Runtime(String),
    /// The caller cancelled the operation before it finished.
    #[error("cancelled")]
    Cancelled,
}

impl RetrievalError {
    /// Whether the same call, unchanged, can succeed later: an embedding call that failed or was
    /// cancelled. A model that is missing or will not load, a failing store and an input the model
    /// refuses do not change on retry.
    pub const fn retryable(&self) -> bool {
        matches!(self, Self::Embed(_) | Self::Cancelled)
    }

    /// An `anyhow` cause as a boxed error whose message holds the whole chain (`{:#}`).
    #[cfg(feature = "intelligence")]
    pub(crate) fn boxed(error: &anyhow::Error) -> Box<dyn std::error::Error + Send + Sync> {
        format!("{error:#}").into()
    }

    /// A vector-store failure.
    #[cfg(feature = "intelligence")]
    pub(crate) fn store(error: &anyhow::Error) -> Self {
        Self::Store(Self::boxed(error))
    }
}

/// Which embedding model to run, and how.
#[cfg(feature = "code-search")]
#[derive(Debug, Clone, Copy)]
pub struct EmbedderSpec<'a> {
    /// The embedding preset (`[documents] embedding_preset`).
    pub preset: &'a str,
    /// Cap on the embedding pool's threads; `0` picks the default.
    pub max_threads: usize,
    /// Texts per model call.
    pub batch_size: usize,
    /// Padded token positions per model call (`[resources] embed_batch_tokens`).
    pub batch_tokens: usize,
    /// Resident-memory ceiling the embedding is sized and backs off under (`[resources]
    /// embed_memory_mb`); `None` is unbounded.
    pub memory_ceiling_bytes: Option<u64>,
    /// ONNX execution provider.
    pub provider: OnnxProvider,
}

#[cfg(feature = "code-search")]
impl<'a> EmbedderSpec<'a> {
    /// The spec `config` selects: its preset and resource limits.
    #[must_use]
    pub fn from_config(config: &'a Config) -> Self {
        Self {
            preset: &config.documents.embedding_preset,
            max_threads: config
                .resources
                .effective_embed_threads(config.documents.embed_max_threads),
            batch_size: config.resources.embed_batch_size,
            batch_tokens: config.resources.embed_batch_tokens,
            memory_ceiling_bytes: config.resources.embed_memory_ceiling_bytes(),
            provider: config.resources.onnx_provider,
        }
    }
}

/// Turns chunk text into vectors.
#[cfg(feature = "code-search")]
pub trait Embedder: Send + Sync {
    /// Vector length of `spec`'s model. Fails for an unknown preset, exactly as loading it would.
    fn dim(&self, spec: &EmbedderSpec<'_>) -> Result<u16, RetrievalError>;

    /// The identity stored vectors carry for `spec`'s model: rows written under one id are never
    /// read as another's, so switching models never mixes vectors. A provider that is not an ONNX
    /// preset treats `spec.preset` as an opaque model name.
    fn model_id(&self, spec: &EmbedderSpec<'_>) -> String;

    /// One vector per text, in order.
    fn embed_batch(&self, spec: &EmbedderSpec<'_>, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError>;

    /// One query vector, with whatever query-side preparation `spec`'s model needs (a prefix, an
    /// instruction). A host whose model needs none can leave the default, which embeds the text as
    /// a batch of one. Without this a query would be embedded as a passage and lose the prefix the
    /// stored rows were written with.
    fn embed_query(&self, spec: &EmbedderSpec<'_>, query: &str) -> Result<Vec<f32>, RetrievalError> {
        self.embed_batch(spec, &[query])?
            .into_iter()
            .next()
            .ok_or_else(|| RetrievalError::ModelUnavailable("the embedder returned no vector".to_string()))
    }
}

/// The vector store a scan writes chunk rows to. Each method logs its own failures where the
/// scan has nothing to do with them.
#[cfg(any(feature = "documents", feature = "code-search"))]
pub trait VectorStore: Send + Sync {
    /// Open the store for the configured preset (creating it when absent). An error means no row
    /// can be written this scan.
    fn open(&self, store: &mut Store, config: &Config) -> Result<(), RetrievalError>;

    /// Whether the repository group still holds the vector store with this `id`: a store that was
    /// wiped, removed or replaced since a view wrote its rows to it is told from the one that holds
    /// them.
    fn holds_store(&self, store: &Store, id: &str) -> bool;

    /// Id of the vector store this `store` has open, if any.
    fn open_store_id(&self, store: &Store) -> Option<String>;

    /// Drop the handle `store` keeps, so the next write reopens.
    fn close(&self, store: &mut Store);

    /// Compact and prune the store after a scan's writes; no-op when the scan never opened it.
    fn maintain(&self, store: &Store);

    /// Write the rows of every embedded batch, one file at a time from its chunk sidecar. Returns
    /// the number of files written.
    #[cfg(feature = "code-search")]
    fn write_code_rows(&self, store: &mut Store, batches: Vec<PendingCodeBatch>, config: &Config) -> usize;

    /// Delete the code rows `paths` leave behind, which left the scan set or stopped being
    /// embed-eligible: the rows of every content no other file of the group still holds. `false`
    /// only when rows that exist could not be deleted.
    #[cfg(feature = "code-search")]
    fn delete_code_rows(&self, store: &mut Store, config: &Config, paths: &[String]) -> bool;
}

/// Per-file deferred-LanceDB-write descriptor. Constructed inside `process_file`'s parallel
/// worker; consumed in the single-threaded apply pass via `DocumentSink::flush`.
///
/// Deliberately **metadata only** — it carries the content hash needed to re-read the persisted
/// `.doc.msgpack` blob at flush time, NOT the chunk text or the embedding vectors. Accumulating the
/// vectors here (one `Vec<f32>` per chunk, hundreds of chunks per document) across an entire corpus
/// was the memory leak this shape fixes: the flush now rebuilds one file's rows at a time.
///
/// Compiled without the `documents` feature too: the ungated component lane builds one so the scan
/// counts its documents the same way, and a build with no document rows simply never queues it.
#[derive(Debug, Clone)]
pub struct PendingDocBatch {
    /// Repository-relative path, forward-slash separated. Becomes the `path`
    /// column in LanceDB.
    pub rel_path: String,
    /// Number of chunks indexed (zero is valid — xberg may yield no chunks
    /// when the file body is empty or below the chunk threshold).
    pub chunk_count: usize,
    /// Length of each chunk's embedding vector. Zero when embeddings are off.
    pub embedding_dim: u16,
    /// Whether this file owes vector rows at flush time. False for the no-embed, empty, and
    /// over-`max_chunks_per_document` cases, whose rows carry no vectors. Decided at construction,
    /// where the document is in hand.
    pub emit_rows: bool,
    /// Whether the doc leaves this pass with its embedding requirement satisfied — persisted onto
    /// the [`crate::store::DocEntry`] so the next pass's unchanged fast path can tell a fully
    /// embedded doc from a tracked-but-vectorless one (issue #44). True when the pass didn't ask to
    /// embed, when vectors are present, or when the doc has no chunks to embed.
    pub embedded: bool,
    /// Whether this pass actually ran an embedding attempt on the doc (embedding requested, freshly
    /// extracted) — even if xberg returned no vectors. Persisted onto
    /// [`crate::store::DocEntry::embed_attempted`] so the unchanged fast path stops re-extracting and
    /// re-embedding a deterministically-unembeddable doc on every scan (issue #44 follow-up). See that
    /// field for the full healing contract.
    pub embed_attempted: bool,
    /// True when this batch came from the cached-blob reuse branch of `extract_and_persist_doc`
    /// rather than a fresh xberg extraction. Drives the `reused_doc_extraction` scan counter — the
    /// observable proof that churn (renames, rewrites) does not re-run extraction or embedding.
    pub reused: bool,
    /// True when the document was chunked by the linear fallback instead of xberg's markdown splitter
    /// (large text-like file; structured data is linear by design and does not count). Drives the `docs_degraded` scan counter.
    pub degraded: bool,
    /// True when structured extraction failed and the file was re-read as `text/plain` (implies
    /// `degraded`). Drives the `docs_text_fallback` scan counter.
    pub text_fallback: bool,
    /// True when the document has more chunks than `[documents] max_chunks_per_document`, so it was
    /// not embedded and is found by the lexical lane only. Drives the `docs_over_chunk_cap` counter.
    pub over_chunk_cap: bool,
    /// Number of xberg processing warnings the extraction carried (a partial extraction). A document
    /// with any is `degraded`; drives the `docs_with_warnings` scan counter.
    pub warnings: usize,
}

/// Where the scan hands a document: extraction, its blob, its chunk rows and their removal.
#[cfg(feature = "documents")]
pub trait DocumentSink: Send + Sync {
    /// Warn once per filter build about `[documents]` settings this build cannot honour.
    fn warn_unavailable_settings(&self, cfg: &DocumentsConfig);

    /// Process one file that has no code grammar: extract it as a document when `[documents]`
    /// admits it. Always returns a result; a file that is not a document is `SkippedNoLang`.
    // Called once per file on the rayon workers: these are the per-file inputs, and an argument
    // struct would only be built and torn down around each call.
    #[allow(clippy::too_many_arguments)]
    fn process(
        &self,
        root: &Path,
        rel: &str,
        filters: &Filters,
        store: &Store,
        config: &Config,
        scope: &str,
        embed: EmbedMode,
    ) -> FileResult;

    /// Timed-out extraction threads still running.
    fn abandoned_extractions(&self) -> usize;

    /// Whether the document embedder embeds now (one probe text).
    fn embedder_ready(&self, config: &Config) -> bool;

    /// Queue up to `budget` batches for documents an earlier scan left owing rows.
    fn requeue(
        &self,
        store: &mut Store,
        config: &Config,
        filters: &Filters,
        scope: &str,
        batches: &mut Vec<PendingDocBatch>,
        budget: &mut usize,
    );

    /// Bring the document store in line with the view's document map: write this scan's documents
    /// (`batches`) and up to `budget` others the store lacks. Returns the number of documents written.
    fn flush(
        &self,
        store: &mut Store,
        config: &Config,
        filters: &Filters,
        batches: Vec<PendingDocBatch>,
        budget: usize,
    ) -> usize;

    /// Drop the entries and rows of documents removed since the last scan.
    fn remove(&self, store: &mut Store, config: &Config, filters: &Filters, stale: &[String]);

    /// Delete the vectors of documents that are no longer embed-eligible. `false` when rows that
    /// exist could not be deleted.
    fn purge_unembedded(&self, store: &mut Store, config: &Config, filters: &Filters, scope: &str) -> bool;
}

/// The embedder and partition a host backend's scan writers use. The adapters share it with
/// [`Retrieval`], so a call to `embedder` or `partition` after `backend` still reaches them: the
/// order of the builder calls cannot split the scan's writes from its searches.
#[cfg(feature = "code-search")]
pub(crate) struct HostWiring {
    pub(crate) embedder: std::sync::Arc<dyn Embedder>,
    pub(crate) partition: Option<String>,
}

/// The retrieval implementations a scan runs with, passed to every scan entry point and held by the
/// engine. Build one with [`Retrieval::none`] and the `embedder`, `vectors` and `documents`
/// builders, or take this build's with [`Retrieval::local`]. Cloning shares the implementations.
#[derive(Clone)]
pub struct Retrieval {
    #[cfg(feature = "code-search")]
    pub(crate) embedder: std::sync::Arc<dyn Embedder>,
    /// Whether `embedder` is this build's own scan embedder rather than a host's. Only its own may
    /// be recomposed to ask an installed `semantic` component first: a host that supplied an
    /// embedder owns it (ADR-0063, #857).
    #[cfg(feature = "code-search")]
    pub(crate) builtin_embedder: bool,
    #[cfg(any(feature = "documents", feature = "code-search"))]
    pub(crate) vectors: std::sync::Arc<dyn VectorStore>,
    #[cfg(feature = "documents")]
    pub(crate) documents: std::sync::Arc<dyn DocumentSink>,
    /// The vector store behind the engine's searches, in place of the build's own (LanceDB) one.
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    pub(crate) backend: std::sync::Arc<dyn crate::vector_backend::VectorBackend>,
    /// Whether the engine takes this build's own backend (`crate::lance::backend::LanceBackend`),
    /// which it can only build once it knows the workspace's repository group.
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    pub(crate) local_backend: bool,
    /// The embedder and partition the host scan writers share with this retrieval, so a builder
    /// call after `backend` still reaches them.
    #[cfg(feature = "code-search")]
    pub(crate) wiring: std::sync::Arc<std::sync::Mutex<HostWiring>>,
    /// Whether document search reads this build's own document lane. A host backend only replaces
    /// it in a build with `code-search`, so a documents-only build keeps the local lane (and its
    /// Lance directory) even when a host backend is installed; host document vectors need
    /// `code-search`.
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    pub(crate) documents_local: bool,
    /// The partition a host's vector rows live under (`VectorNamespace::partition`); `None` uses the
    /// workspace's repository group. A host that vectorises into its own partition sets it with
    /// [`Retrieval::partition`], and its scan writes, sweeps and queries all name the same partition.
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    pub(crate) partition: Option<String>,
}

impl Retrieval {
    /// Use `embedder` for code chunks. The host scan writers share it, so this may be called
    /// before or after [`Retrieval::backend`](crate::scan_retrieval::Retrieval::backend).
    #[cfg(feature = "code-search")]
    #[must_use]
    pub fn embedder(mut self, embedder: std::sync::Arc<dyn Embedder>) -> Self {
        self.embedder = std::sync::Arc::clone(&embedder);
        self.builtin_embedder = false;
        self.wiring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .embedder = embedder;
        self
    }

    /// Write chunk rows to `vectors`.
    #[cfg(any(feature = "documents", feature = "code-search"))]
    #[must_use]
    pub fn vectors(mut self, vectors: std::sync::Arc<dyn VectorStore>) -> Self {
        self.vectors = vectors;
        self
    }

    /// Hand documents to `documents`.
    #[cfg(feature = "documents")]
    #[must_use]
    pub fn documents(mut self, documents: std::sync::Arc<dyn DocumentSink>) -> Self {
        self.documents = documents;
        self
    }

    /// Live this retrieval's vectors in `partition` (`VectorNamespace::partition`) instead of the
    /// workspace's repository group. A host that names its own partition vectorises into it: the
    /// scan's writes, its sweeps and every query then address the same namespace. The host scan
    /// writers share it, so this may be called before or after [`Retrieval::backend`](crate::scan_retrieval::Retrieval::backend).
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    #[must_use]
    pub fn partition(mut self, partition: impl Into<String>) -> Self {
        self.partition = Some(partition.into());
        #[cfg(feature = "code-search")]
        {
            self.wiring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .partition
                .clone_from(&self.partition);
        }
        self
    }

    /// The partition this retrieval's vectors live under, when the host set one.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    #[must_use]
    pub(crate) fn vector_partition(&self) -> Option<&str> {
        self.partition.as_deref()
    }

    /// Whether the engine should build its own backend for the workspace's group.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    #[must_use]
    pub(crate) fn uses_local_backend(&self) -> bool {
        self.local_backend
    }

    /// Whether document search reads this build's own document lane (the case in a documents-only
    /// build, whose host document sink the wiring cannot install).
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    #[must_use]
    pub(crate) fn uses_local_documents(&self) -> bool {
        self.documents_local
    }

    /// The host's backend, when it supplied one.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) fn host_backend(&self) -> Option<std::sync::Arc<dyn crate::vector_backend::VectorBackend>> {
        (!self.local_backend).then(|| std::sync::Arc::clone(&self.backend))
    }

    /// Take this build's own backend, built by the engine once it knows the workspace's group.
    #[cfg(all(
        feature = "intelligence",
        any(feature = "memory", feature = "documents", feature = "code-search")
    ))]
    pub(crate) fn mark_local(mut self) -> Self {
        self.local_backend = true;
        #[cfg(all(feature = "documents", feature = "intelligence"))]
        {
            self.documents_local = true;
        }
        self
    }
}

impl std::fmt::Debug for Retrieval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Retrieval").finish_non_exhaustive()
    }
}

#[cfg(feature = "code-search")]
#[path = "scan_retrieval_backend.rs"]
pub(crate) mod backend_vectors;
#[path = "scan_retrieval_inert.rs"]
mod inert;

#[cfg(all(test, feature = "code-search"))]
#[path = "scan_retrieval_backend_tests.rs"]
mod backend_tests;

#[cfg(all(test, feature = "code-search"))]
#[path = "scan_retrieval_tests.rs"]
mod tests;
