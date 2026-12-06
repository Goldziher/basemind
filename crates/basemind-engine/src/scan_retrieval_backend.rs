//! The host backend as the scan's row store. A host that supplies a [`VectorBackend`] owns where
//! its rows live, but not what they are: the scan still writes the code chunks it extracted and
//! embedded, under the same namespace its queries use, so `code_search`'s semantic lane answers.
//! It lives in the core layer because [`Retrieval::backend`](super::Retrieval) binds it, and the
//! core may not reach the retrieval layer's Lance scanner.

use std::sync::Arc;

use crate::config::Config;
#[cfg(feature = "code-search")]
use crate::scan_retrieval::{Embedder, PendingCodeBatch};
use crate::scan_retrieval::{RetrievalError, VectorStore};
use crate::store::Store;
#[cfg(feature = "code-search")]
use crate::vector_backend::{Collection, RowKey, sweep_dead};
use crate::vector_backend::{VectorBackend, VectorNamespace};

/// A [`VectorStore`] over the host's [`VectorBackend`].
pub struct BackendVectors {
    backend: Arc<dyn VectorBackend>,
    /// The embedding model the rows are written with, and the one the queries embed through. Its
    /// `model_id` and `dim` are the namespace's, so writes and searches address the same rows. It
    /// is shared with the retrieval, so a builder call after the backend still reaches it.
    #[cfg(feature = "code-search")]
    wiring: Arc<std::sync::Mutex<crate::scan_retrieval::HostWiring>>,
    /// The caller's partition (`Retrieval::partition`), `None` for the repository group.
    #[cfg(not(feature = "code-search"))]
    partition: Option<String>,
}

impl BackendVectors {
    /// The scan side of `backend`, writing rows under `embedder`'s namespace.
    #[cfg(feature = "code-search")]
    #[cfg(test)]
    #[must_use]
    pub fn new(backend: Arc<dyn VectorBackend>, embedder: Arc<dyn Embedder>, partition: Option<String>) -> Self {
        Self::with_wiring(
            backend,
            Arc::new(std::sync::Mutex::new(crate::scan_retrieval::HostWiring {
                embedder,
                partition,
            })),
        )
    }

    /// The scan side of `backend`, sharing the retrieval's live wiring.
    #[cfg(feature = "code-search")]
    #[must_use]
    pub(crate) fn with_wiring(
        backend: Arc<dyn VectorBackend>,
        wiring: Arc<std::sync::Mutex<crate::scan_retrieval::HostWiring>>,
    ) -> Self {
        Self { backend, wiring }
    }

    /// The scan side of `backend` in a build without code rows.
    #[cfg(not(feature = "code-search"))]
    #[must_use]
    pub fn new(backend: Arc<dyn VectorBackend>, partition: Option<String>) -> Self {
        Self { backend, partition }
    }

    /// The one namespace rule the scan's writes and sweeps share with every query.
    #[cfg(feature = "code-search")]
    fn namespace(&self, store: &Store, config: &Config) -> Result<VectorNamespace, RetrievalError> {
        // Clone under the lock and call the embedder after dropping it: a host embedder may load or
        // re-enter, and must not block every scan worker behind this mutex.
        let (embedder, partition) = {
            let wiring = self.wiring.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (Arc::clone(&wiring.embedder), wiring.partition.clone())
        };
        host_namespace(store, config, embedder.as_ref(), partition.as_deref())
    }
}

/// The namespace a host backend's scans write to and its searches read from: the caller's
/// partition (`Retrieval::partition`) or the repository group, and `embedder`'s model and
/// dimension. Shared with the document sink so both scan lanes and every query agree.
#[cfg(feature = "code-search")]
pub(crate) fn host_namespace(
    store: &Store,
    config: &Config,
    embedder: &dyn Embedder,
    partition: Option<&str>,
) -> Result<VectorNamespace, RetrievalError> {
    let spec = crate::scan_retrieval::EmbedderSpec::from_config(config);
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
    fn write_code_rows(&self, store: &mut Store, batches: Vec<PendingCodeBatch>, config: &Config) -> usize {
        // Embeddings are off for this scan: no row can answer the semantic lane, and a zero-length
        // vector would be refused by a real backend.
        if !batches.iter().any(|batch| batch.embedding_dim > 0) {
            return 0;
        }
        let ns = match self.namespace(store, config) {
            Ok(ns) => ns,
            Err(error) => {
                tracing::warn!(%error, "code vector rows: the host embedder's namespace is unknown");
                return 0;
            }
        };
        let mut written: ahash::AHashSet<String> = ahash::AHashSet::new();
        let mut files_written = 0usize;
        let mut settled: Vec<String> = Vec::new();
        for batch in batches {
            // A file with no vectors is settled by the scan itself; there is no row to write.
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
                Ok(Some(blob))
                    if blob.embedding_dim == ns.dim
                        && blob.embeddings.len() == blob.chunks.len()
                        && !blob.chunks.is_empty() =>
                {
                    blob
                }
                // The sidecar has no vectors of this namespace (a legacy or torn blob): the file's
                // next chunking rewrites it, so it is settled without rows exactly as the local
                // flush settles one.
                Ok(Some(_)) => {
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
            // `chunk_and_embed` already embedded these chunks through the retrieval's embedder and
            // persisted the vectors; re-embedding here would pay a remote or metered model twice and
            // could disagree with the cache the next scan reuses.
            let rows: Vec<crate::vector_backend::VectorRow> = blob
                .chunks
                .into_iter()
                .zip(blob.embeddings)
                .map(|(chunk, vector)| crate::vector_backend::VectorRow {
                    key: RowKey(chunk.chunk_id),
                    parent: Some(batch.blob_hash.clone()),
                    vector,
                    text: chunk.text,
                    ..crate::vector_backend::VectorRow::default()
                })
                .collect();
            if let Err(error) = self
                .backend
                .upsert(&ns, Collection::Code, crate::vector_backend::RowBatch(rows))
            {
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
        let ns = match self.namespace(store, config) {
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
