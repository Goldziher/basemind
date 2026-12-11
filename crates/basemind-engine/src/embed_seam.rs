//! The embedding seam: one interface the core's in-process embedder and a `semantic` component
//! both implement.
//!
//! The retrieval tier turns text into vectors (`crate::embeddings`). That computation is the heavy
//! half of the tier: ONNX Runtime and the preset weights. [`Embedder`] is that half as a value, so
//! a batch can be vectorised by an out-of-process helper without the caller knowing which side ran
//! it (ADR-0063, #857).
//!
//! The interface is deliberately narrow: a helper answers vectors for texts the host holds, and
//! reads no file. The host keeps the vector store, the namespaces and every search, which is why a
//! component can be installed or removed without a stored vector moving. A preset the helper does
//! not cover — the static tier the core computes itself — never reaches it: the core checks the
//! preset's backend before asking.

use std::path::Path;
use std::sync::{Arc, OnceLock};

/// An embedding engine the retrieval tier can ask before the one compiled into the core.
///
/// Implementations are synchronous and return one vector per text, in request order. A failure is
/// the batch's failure, never a panic: the caller falls back to the in-process embedder for exactly
/// that batch and records the reason.
pub trait Embedder: Send + Sync {
    /// Embed `texts` with the preset `model` names, one vector per text in order.
    ///
    /// # Errors
    ///
    /// Why the batch could not be embedded: an unknown or uncovered preset, a model that could not
    /// be loaded or run, or an answer of the wrong shape. The message is what the caller logs before
    /// embedding the batch in process.
    fn embed_batch(&self, model: &str, texts: &[&str]) -> Result<Vec<Vec<f32>>, String>;
}

/// A host's factory for the embedder an installed component backs, keyed by the workspace root (the
/// repository whose `[components]` decides it).
pub type EmbedderFactory = dyn Fn(&Path) -> Option<Arc<dyn Embedder>> + Send + Sync;

static HOST: OnceLock<Arc<EmbedderFactory>> = OnceLock::new();

/// Install the process-global component host. Called once by the binary; later calls are ignored,
/// and a library embedder that installs none gets the embedder compiled into the core.
pub fn install_host(factory: Arc<EmbedderFactory>) {
    let _ = HOST.set(factory);
}

/// The embedder `root`'s installed component backs, when a host was installed and answers.
#[must_use]
pub fn host_embedder(root: &Path) -> Option<Arc<dyn Embedder>> {
    HOST.get()?.as_ref()(root)
}

#[cfg(test)]
#[path = "embed_seam_tests.rs"]
mod tests;
