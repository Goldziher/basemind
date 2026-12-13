//! The reranking seam: a [`Reranker`] scores candidate texts against a query, best first. The
//! engine's searches take one instead of calling xberg, so a host can supply another model, a
//! remote one, or none. No signature here names an xberg type, and the module compiles without the
//! in-core stack: a `documents` or `code-search` build reaches a component's reranker through it
//! (ADR-0064).
//!
//! [`XbergReranker`](crate::embeddings::XbergReranker) is the in-core implementation, compiled only
//! with the `intelligence` tier.

use std::sync::Arc;

use crate::scan_retrieval::RetrievalError;

/// What stops one rerank call: the caller's cancellation check. A reranker that runs long polls
/// [`RerankControl::check`] between steps; one that cannot be interrupted checks once before it starts.
/// The engine's `CallControl` converts into it, so no call-control type is named in this layer.
#[derive(Clone, Copy)]
pub struct RerankControl<'a> {
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a> RerankControl<'a> {
    /// A control that stops when `cancelled` returns `true`.
    #[must_use]
    pub fn new(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self { cancelled }
    }

    /// A control that never stops the call.
    #[must_use]
    pub fn none() -> RerankControl<'static> {
        RerankControl { cancelled: &never }
    }

    /// Whether the call must stop.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        (self.cancelled)()
    }

    /// `Ok` while the call may continue.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Cancelled`] once the caller has cancelled.
    pub fn check(&self) -> Result<(), RetrievalError> {
        if self.is_cancelled() {
            return Err(RetrievalError::Cancelled);
        }
        Ok(())
    }
}

fn never() -> bool {
    false
}

impl std::fmt::Debug for RerankControl<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RerankControl")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// A host's factory for the reranker an installed component backs, keyed by the workspace root (the
/// repository whose `[components]` decides it) and the preset the search's configuration selected.
pub type RerankerFactory = dyn Fn(&std::path::Path, &str) -> Option<Arc<dyn Reranker>> + Send + Sync;

static HOST: std::sync::OnceLock<Arc<RerankerFactory>> = std::sync::OnceLock::new();

/// Install the process-global reranker host. Called once by the binary; later calls are ignored, and
/// a library embedder that installs none keeps the reranker compiled into the core.
pub fn install_host(factory: Arc<RerankerFactory>) {
    let _ = HOST.set(factory);
}

/// The reranker `root`'s installed component backs for `preset`, when a host was installed and
/// answers.
#[must_use]
pub fn host_reranker(root: &std::path::Path, preset: &str) -> Option<Arc<dyn Reranker>> {
    HOST.get()?.as_ref()(root, preset)
}

/// Scores `docs` against `query` for a search's rerank stage.
pub trait Reranker: Send + Sync + std::fmt::Debug {
    /// `(index into docs, score)` for at most `top` of `docs`, best first. An index outside `docs`
    /// is a failure of the reranker, which the search reports as its rerank lane being unavailable.
    /// `control` carries the call's cancellation; a cancelled call returns
    /// [`RetrievalError::Cancelled`].
    fn rerank(
        &self,
        query: &str,
        docs: &[&str],
        top: usize,
        control: &RerankControl<'_>,
    ) -> Result<Vec<(usize, f32)>, RetrievalError>;
}

/// Skips the rerank stage: the search keeps its fused order and reports the stage as skipped.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoReranker;

impl Reranker for NoReranker {
    fn rerank(
        &self,
        _query: &str,
        _docs: &[&str],
        _top: usize,
        _control: &RerankControl<'_>,
    ) -> Result<Vec<(usize, f32)>, RetrievalError> {
        Err(RetrievalError::ModelUnavailable(
            "the rerank stage was skipped: no reranker is configured".to_string(),
        ))
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// The host factory is keyed by both the workspace root and the preset: a repository that
    /// installs the helper answers for the preset its configuration selected and nothing else.
    #[test]
    fn a_host_factory_answers_for_its_root_and_preset() {
        #[derive(Debug)]
        struct Fake;

        impl Reranker for Fake {
            fn rerank(
                &self,
                _query: &str,
                _docs: &[&str],
                _top: usize,
                _control: &RerankControl<'_>,
            ) -> Result<Vec<(usize, f32)>, RetrievalError> {
                Ok(Vec::new())
            }
        }

        install_host(Arc::new(|root: &std::path::Path, preset: &str| {
            (root == std::path::Path::new("/served") && preset == "balanced")
                .then(|| Arc::new(Fake) as Arc<dyn Reranker>)
        }));
        assert!(host_reranker(std::path::Path::new("/served"), "balanced").is_some());
        assert!(host_reranker(std::path::Path::new("/served"), "fast").is_none());
        assert!(host_reranker(std::path::Path::new("/other"), "balanced").is_none());
    }

    #[test]
    fn no_reranker_reports_the_stage_as_skipped() {
        let error = NoReranker
            .rerank("query", &["a", "b"], 2, &RerankControl::none())
            .unwrap_err();
        assert!(error.to_string().contains("skipped"), "{error}");
    }
}
