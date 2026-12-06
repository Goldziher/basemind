//! The host backend as the scan's row store: a host that supplies a [`VectorBackend`] owns its
//! rows, so this lane writes none and removes only through the backend's safe sweep. It lives in
//! the core layer because [`Retrieval::backend`](super::Retrieval::backend) binds it, and the core
//! may not reach the retrieval layer's Lance scanner.

use std::sync::Arc;

use crate::config::Config;
#[cfg(feature = "code-search")]
use crate::scan_retrieval::PendingCodeBatch;
use crate::scan_retrieval::{RetrievalError, VectorStore};
use crate::store::Store;
#[cfg(feature = "code-search")]
use crate::vector_backend::{Collection, RowKey, sweep_dead};
use crate::vector_backend::{VectorBackend, VectorNamespace};

/// A [`VectorStore`] over the host's [`VectorBackend`].
pub struct BackendVectors {
    backend: Arc<dyn VectorBackend>,
}

impl BackendVectors {
    /// The scan side of `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn VectorBackend>) -> Self {
        Self { backend }
    }
}

/// The namespace a scan's sweep names: the store's group and the configured preset. The dimension
/// is the host's to know; the local backend's rows are written by its own scanner, never this lane.
#[cfg(feature = "code-search")]
fn namespace(store: &Store, config: &Config) -> VectorNamespace {
    VectorNamespace {
        partition: store.identity.group.as_str().to_string(),
        model: crate::vector_backend::ModelId(config.documents.embedding_preset.clone()),
        dim: 0,
    }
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
    fn write_code_rows(&self, _store: &mut Store, _batches: Vec<PendingCodeBatch>, _model: &str) -> usize {
        // The host writes its own rows.
        0
    }

    #[cfg(feature = "code-search")]
    fn delete_code_rows(&self, store: &mut Store, config: &Config, paths: &[String]) -> bool {
        let ns = namespace(store, config);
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
