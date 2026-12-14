//! A [`Retrieval`] with no retrieval stack behind it: the core layer's own tests may not reach the
//! retrieval modules (`tests/layering.rs`), so they scan with no embedder, no vector store and no
//! document lane, and a host builds its own bundle from it. A test of what the real stack does
//! lives with it, in the retrieval layer.

#[cfg(feature = "documents")]
use std::path::Path;

use super::Retrieval;
#[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
use super::RetrievalError;
#[cfg(any(feature = "documents", feature = "code-search"))]
use super::VectorStore;
#[cfg(any(feature = "documents", feature = "code-search"))]
use crate::config::Config;
#[cfg(any(feature = "documents", feature = "code-search"))]
use crate::store::Store;

/// The seams of a build without a retrieval stack.
#[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
struct Inert;

impl Retrieval {
    /// No embedder, vector store or document lane: a code embedding fails, no vector store opens,
    /// and every file without a grammar is skipped. The starting point of a host-built bundle.
    #[must_use]
    pub fn none() -> Self {
        Self {
            #[cfg(feature = "code-search")]
            embedder: std::sync::Arc::new(Inert),
            #[cfg(feature = "code-search")]
            builtin_embedder: false,
            #[cfg(any(feature = "documents", feature = "code-search"))]
            vectors: std::sync::Arc::new(Inert),
            #[cfg(feature = "documents")]
            documents: std::sync::Arc::new(Inert),
            #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
            backend: std::sync::Arc::new(Inert),
            #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
            local_backend: false,
            #[cfg(feature = "code-search")]
            wiring: std::sync::Arc::new(std::sync::Mutex::new(super::HostWiring {
                embedder: std::sync::Arc::new(Inert),
                partition: None,
            })),
            #[cfg(all(feature = "documents", feature = "intelligence"))]
            documents_local: true,
            #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
            partition: None,
        }
    }
}

#[cfg(any(feature = "documents", feature = "code-search"))]
fn absent() -> RetrievalError {
    RetrievalError::ModelUnavailable("no retrieval stack in this scan".to_string())
}

#[cfg(feature = "code-search")]
impl super::Embedder for Inert {
    fn dim(&self, _spec: &super::EmbedderSpec<'_>) -> Result<u16, RetrievalError> {
        Err(absent())
    }

    fn model_id(&self, spec: &super::EmbedderSpec<'_>) -> String {
        spec.preset.to_string()
    }

    fn embed_batch(&self, _spec: &super::EmbedderSpec<'_>, _texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        Err(absent())
    }
}

#[cfg(any(feature = "documents", feature = "code-search"))]
impl VectorStore for Inert {
    fn open(&self, _store: &mut Store, _config: &Config) -> Result<(), RetrievalError> {
        Err(absent())
    }

    fn holds_store(&self, _store: &Store, _id: &str) -> bool {
        false
    }

    fn open_store_id(&self, _store: &Store) -> Option<String> {
        None
    }

    fn close(&self, _store: &mut Store) {}

    fn maintain(&self, _store: &Store) {}

    #[cfg(feature = "code-search")]
    fn write_code_rows(
        &self,
        _store: &mut Store,
        _batches: Vec<crate::scanner_code::PendingCodeBatch>,
        _config: &Config,
    ) -> usize {
        0
    }

    #[cfg(feature = "code-search")]
    fn delete_code_rows(&self, _store: &mut Store, _config: &Config, _paths: &[String]) -> bool {
        true
    }
}

#[cfg(feature = "documents")]
impl super::DocumentSink for Inert {
    fn warn_unavailable_settings(&self, _cfg: &crate::config::DocumentsConfig) {}

    fn process(
        &self,
        _root: &Path,
        rel: &str,
        _filters: &crate::scanner_filter::Filters,
        _store: &Store,
        _config: &Config,
        _scope: &str,
        _embed: crate::scanner::EmbedMode,
    ) -> crate::scanner::FileResult {
        crate::scanner::FileResult::bare(rel.to_string(), crate::scanner::FileStatus::SkippedNoLang)
    }

    fn abandoned_extractions(&self) -> usize {
        0
    }

    fn embedder_ready(&self, _config: &Config) -> bool {
        false
    }

    fn requeue(
        &self,
        _store: &mut Store,
        _config: &Config,
        _filters: &crate::scanner_filter::Filters,
        _scope: &str,
        _batches: &mut Vec<super::PendingDocBatch>,
        _budget: &mut usize,
    ) {
    }

    fn flush(
        &self,
        _store: &mut Store,
        _config: &Config,
        _filters: &crate::scanner_filter::Filters,
        _batches: Vec<super::PendingDocBatch>,
        _budget: usize,
    ) -> usize {
        0
    }

    fn remove(
        &self,
        _store: &mut Store,
        _config: &Config,
        _filters: &crate::scanner_filter::Filters,
        _stale: &[String],
    ) {
    }

    fn purge_unembedded(
        &self,
        _store: &mut Store,
        _config: &Config,
        _filters: &crate::scanner_filter::Filters,
        _scope: &str,
    ) -> bool {
        true
    }
}

/// No vector store: every search finds nothing, and a write is accepted and dropped.
#[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
impl crate::vector_backend::VectorBackend for Inert {
    fn capabilities(
        &self,
        _ns: &crate::vector_backend::VectorNamespace,
    ) -> Result<crate::vector_backend::VectorCapabilities, RetrievalError> {
        Ok(crate::vector_backend::VectorCapabilities {
            lexical: false,
            host_collected: true,
        })
    }

    fn upsert(
        &self,
        _ns: &crate::vector_backend::VectorNamespace,
        _collection: crate::vector_backend::Collection,
        _rows: crate::vector_backend::RowBatch,
    ) -> Result<(), RetrievalError> {
        Ok(())
    }

    fn delete(
        &self,
        _ns: &crate::vector_backend::VectorNamespace,
        _collection: crate::vector_backend::Collection,
        _keys: &[crate::vector_backend::RowKey],
        _filter: &crate::vector_backend::Filter,
    ) -> Result<(), RetrievalError> {
        Ok(())
    }

    fn present(
        &self,
        _ns: &crate::vector_backend::VectorNamespace,
        _collection: crate::vector_backend::Collection,
        _keys: &[crate::vector_backend::RowKey],
    ) -> Result<crate::vector_backend::KeySet, RetrievalError> {
        Ok(crate::vector_backend::KeySet::default())
    }

    fn stamps(
        &self,
        _ns: &crate::vector_backend::VectorNamespace,
        _collection: crate::vector_backend::Collection,
        _keys: &[crate::vector_backend::RowKey],
    ) -> Result<ahash::AHashMap<crate::vector_backend::RowKey, i64>, RetrievalError> {
        Ok(ahash::AHashMap::new())
    }

    fn clear(
        &self,
        _ns: &crate::vector_backend::VectorNamespace,
        _collection: crate::vector_backend::Collection,
        _filter: &crate::vector_backend::Filter,
    ) -> Result<(), RetrievalError> {
        Ok(())
    }

    fn nearest(
        &self,
        _ns: &crate::vector_backend::VectorNamespace,
        _collection: crate::vector_backend::Collection,
        _query: &[f32],
        _filter: &crate::vector_backend::Filter,
        _k: usize,
    ) -> Result<Vec<crate::vector_backend::VectorHit>, RetrievalError> {
        Ok(Vec::new())
    }

    fn lexical(
        &self,
        _ns: &crate::vector_backend::VectorNamespace,
        _collection: crate::vector_backend::Collection,
        _text: &str,
        _filter: &crate::vector_backend::Filter,
        _k: usize,
        _fuzzy: bool,
    ) -> Result<Vec<crate::vector_backend::VectorHit>, RetrievalError> {
        Ok(Vec::new())
    }

    fn maintain(&self, _ns: &crate::vector_backend::VectorNamespace) -> Result<(), RetrievalError> {
        Ok(())
    }
}
