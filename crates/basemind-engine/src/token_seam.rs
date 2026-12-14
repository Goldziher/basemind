//! The tokenizer seam: one interface the core's in-process o200k counter and a `semantic` component
//! both implement (#854).
//!
//! Token counts feed telemetry savings and `basemind admin tokens`; the o200k tables are data the
//! core need not link when a helper can answer the count. The seam carries strings and numbers
//! only and compiles in every build.

use std::path::Path;
use std::sync::{Arc, OnceLock};

/// A tokenizer that counts o200k tokens for a batch of texts.
///
/// Implementations are synchronous and return one count per text in request order. A failure lets
/// the caller fall back to the in-process counter or the `bytes / 4` heuristic.
pub trait Tokenizer: Send + Sync {
    /// The o200k token count of each text, in request order.
    ///
    /// # Errors
    ///
    /// Why the batch could not be counted: a component that is unavailable, a tokenizer that could
    /// not be loaded, or an answer of the wrong shape.
    fn count_batch(&self, texts: &[&str]) -> Result<Vec<u64>, String>;
}

/// A host's factory for the tokenizer an installed component backs. The root is the repository
/// whose `[components]` decides it, or `None` for a process-wide caller such as `admin tokens`.
pub type TokenizerFactory = dyn Fn(Option<&Path>) -> Option<Arc<dyn Tokenizer>> + Send + Sync;

static HOST: OnceLock<Arc<TokenizerFactory>> = OnceLock::new();

/// Install the process-global tokenizer host. Called once by the binary; later calls are ignored,
/// and a library embedder that installs none keeps the tier compiled into the core.
pub fn install_host(factory: Arc<TokenizerFactory>) {
    let _ = HOST.set(factory);
}

/// The tokenizer an installed component backs for `root`, when a host was installed and answers.
#[must_use]
pub fn host_tokenizer(root: Option<&Path>) -> Option<Arc<dyn Tokenizer>> {
    HOST.get()?.as_ref()(root)
}

#[cfg(test)]
#[path = "token_seam_tests.rs"]
mod tests;
