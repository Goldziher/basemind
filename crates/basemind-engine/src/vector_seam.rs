//! The vector backend a host installs (ADR-0065).
//!
//! The engine chooses a workspace's vector store at [`Workspace::vector_backend`](crate::api) time:
//! a retrieval stack that names a backend wins, else this module's process-global factory is asked,
//! else this build's LanceDB store answers. The factory receives the workspace root (whose
//! `[components]` decides it) and the repository group, so a host can address the same datasets
//! without the engine naming a component (ADR-0039).
//!
//! The host computes the namespace, not the engine: the model and dimension a workspace's rows
//! carry are the host's to know (the helper may serve a preset this build's table does not hold),
//! and asking the engine for `VectorNamespace` would load this build's embedding model before the
//! host had a chance to answer. The host derives the same model id and dimension from the preset
//! table without loading anything.
//!
//! The factory answers `None` for a workspace it does not serve; the engine then keeps its own
//! store, so installing a factory can never leave a workspace without a backend.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use crate::vector_backend::VectorBackend;
use crate::workspace_id::GroupId;

/// What a host needs to name the datasets a vector backend serves.
#[derive(Debug)]
pub struct VectorHostRequest<'a> {
    /// The workspace root whose configuration decides whether the host serves it.
    pub root: &'a Path,
    /// The repository group the workspace's stores belong to.
    pub group: &'a GroupId,
}

/// A host's factory for the vector backend an installed component backs.
pub type VectorBackendFactory = dyn Fn(&VectorHostRequest<'_>) -> Option<Arc<dyn VectorBackend>> + Send + Sync;

static HOST: OnceLock<Arc<VectorBackendFactory>> = OnceLock::new();

/// Install the process-global vector host. Called once by the binary; later calls are ignored, and
/// a library embedder that installs none keeps the backend compiled into the core.
pub fn install_host(factory: Arc<VectorBackendFactory>) {
    let _ = HOST.set(factory);
}

/// The vector backend `request`'s host backs, when one was installed and answers.
#[must_use]
pub fn host_backend(request: &VectorHostRequest<'_>) -> Option<Arc<dyn VectorBackend>> {
    HOST.get()?.as_ref()(request)
}
