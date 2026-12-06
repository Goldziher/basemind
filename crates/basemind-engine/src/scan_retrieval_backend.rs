//! The host backend as the scan's row store. A host that supplies a [`VectorBackend`] owns where
//! its rows live, but not what they are: the scan still writes the code chunks it extracted and
//! embedded, under the same namespace its queries use, so `code_search`'s semantic lane answers.
//! It lives in the core layer because [`Retrieval::backend`](super::Retrieval) binds it, and the
//! core may not reach the retrieval layer's Lance scanner.

use std::sync::Arc;

use crate::config::Config;
#[cfg(feature = "code-search")]
use crate::scan_retrieval::PendingCodeBatch;
use crate::scan_retrieval::{RetrievalError, VectorStore};
use crate::store::Store;
#[cfg(feature = "code-search")]
use crate::vector_backend::{Collection, RowKey, sweep_dead};
use crate::vector_backend::{VectorBackend, VectorNamespace};
#[cfg(feature = "code-search")]
use crate::scan_retrieval::{Embedder, EmbedderSpec};

/// A [`VectorStore`] over the host's [`VectorBackend`].
pub struct BackendVectors {
    backend: Arc<dyn VectorBackend>,
    /// The embedding model the rows are written with, and the one the queries embed through. Its
    /// `model_id` and `dim` are the namespace's, so writes and searches address the same rows.
    #[cfg(feature = "code-search")]
    embedder: Arc<dyn Embedder>,
    /// The caller's partition (`Retrieval::partition`), `None` for the repository group.
    partition: Option<String>,
}

impl BackendVectors {
    /// The scan side of `backend`, writing rows under `embedder`'s namespace.
    #[cfg(feature = "code-search")]
    #[must_use]
    pub fn new(
        backend: Arc<dyn VectorBackend>,
        embedder: Arc<dyn Embedder>,
        partition: Option<String>,
    ) -> Self {
        Self {
            backend,
            embedder,
            partition,
        }
    }

    /// The scan side of `backend` in a build without code rows.
    #[cfg(not(feature = "code-search"))]
    #[must_use]
    pub fn new(backend: Arc<dyn VectorBackend>, partition: Option<String>) -> Self {
        Self { backend, partition }
    }

    /// The namespace `store`'s rows live in, resolved exactly as [`Workspace::vector_namespace`]
    /// resolves a query's: the caller's partition or the repository group, and the embedder's model
    /// and dimension. A failure means no row can be written this scan.
    #[cfg(feature = "code-search")]
    fn namespace(
        &self,
        store: &crate::store::Store,
        config: &Config,
        preset: &str,
    ) -> Result<VectorNamespace, RetrievalError> {
        let _ = preset;
        host_namespace(store, config, self.embedder.as_ref(), self.partition.as_deref())
    }

    /// The namespace for a write, whose only model name is the preset the scan was configured with.
    #[cfg(feature = "code-search")]
    fn write_namespace(&self, store: &crate::store::Store, preset: &str) -> Result<VectorNamespace, RetrievalError> {
        let spec = EmbedderSpec {
            preset,
            max_threads: 0,
            batch_size: 64,
            batch_tokens: 0,
            provider: crate::config::OnnxProvider::default(),
        };
        let dim = self.embedder.dim(&spec)?;
        Ok(VectorNamespace {
            partition: self
                .partition
                .clone()
                .unwrap_or_else(|| store.identity.group.as_str().to_string()),
            model: crate::vector_backend::ModelId(self.embedder.model_id(&spec)),
            dim,
        })
    }
}

/// The namespace a host backend's scans write to and its searches read from: the caller's
/// partition (`Retrieval::partition`) or the repository group, and `embedder`'s model and
/// dimension. Shared with the document sink so both scan lanes and every query agree.
#[cfg(feature = "code-search")]
pub(crate) fn host_namespace(
    store: &crate::store::Store,
    config: &Config,
    embedder: &dyn Embedder,
    partition: Option<&str>,
) -> Result<VectorNamespace, RetrievalError> {
    let spec = EmbedderSpec::from_config(config);
    let dim = embedder.dim(&spec)?;
    Ok(VectorNamespace {
        partition: partition
            .map(str::to_string)
            .unwrap_or_else(|| store.identity.group.as_str().to_string()),
        model: crate::vector_backend::ModelId(embedder.model_id(&spec)),
        dim,
    })
}

impl VectorStore for BackendVectors {
    fn open(&self, _store: &mut Store, _config: &Config) -> Result<(), RetrievalError> {
        Ok(())
    }

    fn holds_store(&self, _store: &Store, _id: &str) -> bool {
        true
    }

    fn open_store_id(&self, _store: &Store) -> Option<String> {
        None
    }

    fn close(&self, _store: &mut Store) {}

    fn maintain(&self, _store: &Store) {
        // The host owns its backend's maintenance.
    }

    #[cfg(feature = "code-search")]
    fn write_code_rows(&self, store: &mut Store, batches: Vec<PendingCodeBatch>, model: &str) -> usize {
        // Embeddings are off for this scan: no row can answer the semantic lane, and a zero-length
        // vector would be refused by a real backend.
        if !batches.iter().any(|batch| batch.embedding_dim > 0) {
            return 0;
        }
        let ns = match self.write_namespace(store, model) {
            Ok(ns) => ns,
            Err(error) => {
                tracing::warn!(%error, "code vector rows: the host embedder's namespace is unknown");
                return 0;
            }
        };
        let spec = EmbedderSpec {
            preset: model,
            max_threads: 0,
            batch_size: 64,
            batch_tokens: 0,
            provider: crate::config::OnnxProvider::default(),
        };
        let mut written: ahash::AHashSet<String> = ahash::AHashSet::new();
        let mut files_written = 0usize;
        let mut settled: Vec<String> = Vec::new();
        for batch in batches {
            if batch.embedding_dim == 0 {
                continue;
            }
            if written.contains(&batch.blob_hash) {
                // The content's rows went earlier in this call; this file is satisfied by them.
                files_written += 1;
                settled.push(batch.rel_path);
                continue;
            }
            let blob = match store.read_chunks_by_hex(&batch.blob_hash) {
                Ok(Some(blob)) if !blob.chunks.is_empty() => blob,
                Ok(Some(_)) => {
                    // No chunks: nothing to embed, but the file has no owed rows either.
                    settled.push(batch.rel_path);
                    continue;
                }
                Ok(None) => {
                    tracing::warn!(rel = %batch.rel_path, "chunk sidecar missing at flush; no vector rows to write");
                    settled.push(batch.rel_path);
                    continue;
                }
                Err(error) => {
                    tracing::warn!(rel = %batch.rel_path, ?error, "re-read chunk sidecar failed; skipping vector rows");
                    continue;
                }
            };
            let texts: Vec<&str> = blob.chunks.iter().map(|chunk| chunk.text.as_str()).collect();
            let embeddings = match self.embedder.embed_batch(&spec, &texts) {
                Ok(embeddings) if embeddings.len() == blob.chunks.len() => embeddings,
                Ok(_) => {
                    tracing::warn!(rel = %batch.rel_path, "the host embedder returned a short batch");
                    continue;
                }
                Err(error) => {
                    tracing::warn!(rel = %batch.rel_path, %error, "the host embedder failed; the file stays owed");
                    continue;
                }
            };
            let rows: Vec<crate::vector_backend::VectorRow> = blob
                .chunks
                .into_iter()
                .zip(embeddings)
                .map(|(chunk, vector)| crate::vector_backend::VectorRow {
                    key: RowKey(chunk.chunk_id),
                    parent: Some(batch.blob_hash.clone()),
                    vector,
                    text: chunk.text,
                    ..crate::vector_backend::VectorRow::default()
                })
                .collect();
            if let Err(error) = self.backend.upsert(
                &ns,
                Collection::Code,
                crate::vector_backend::RowBatch(rows),
            ) {
                tracing::warn!(rel = %batch.rel_path, %error, "the host backend did not store the code rows");
                continue;
            }
            written.insert(batch.blob_hash.clone());
            files_written += 1;
            settled.push(batch.rel_path);
        }
        store.pending_vectors.settle_code(&settled);
        files_written
    }

    #[cfg(feature = "code-search")]
    fn delete_code_rows(&self, store: &mut Store, config: &Config, paths: &[String]) -> bool {
        let preset = &config.documents.embedding_preset;
        let ns = match self.namespace(store, config, preset) {
            Ok(ns) => ns,
            Err(error) => {
                tracing::warn!(%error, "code vector sweep: the namespace is unknown; no rows deleted");
                return false;
            }
        };
        let Ok(liveness) = store.group_content_liveness() else {
            tracing::warn!("code vector sweep: the group's liveness is unknown; no rows deleted");
            return false;
        };
        let leaving: ahash::AHashSet<&str> = paths.iter().map(String::as_str).collect();
        let staying: ahash::AHashSet<&str> = store
            .index
            .files
            .iter()
            .filter(|(rel, _)| !leaving.contains(rel.to_str_lossy().as_ref()))
            .map(|(_, entry)| entry.hash_hex.as_str())
            .collect();
        let mut dead: Vec<RowKey> = store
            .index
            .files
            .iter()
            .filter(|(rel, _)| leaving.contains(rel.to_str_lossy().as_ref()))
            .map(|(_, entry)| entry.hash_hex.as_str())
            .filter(|hash| !staying.contains(hash) && !liveness.siblings_hold(hash))
            .map(|hash| RowKey(hash.to_string()))
            .collect();
        dead.sort_unstable();
        dead.dedup();
        match sweep_dead(self.backend.as_ref(), &ns, Collection::Code, &dead) {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(?error, "code vector sweep failed; the host backend keeps its rows");
                false
            }
        }
    }
}
