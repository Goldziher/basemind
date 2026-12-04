//! An [`Embedder`] over a [`tower::Service`].

use basemind_engine::scan_retrieval::{Embedder, EmbedderSpec, RetrievalError};
use tokio::runtime::Handle;
use tower::Service;

use crate::caller::Caller;
use crate::classify::BoxError;

const WHAT: &str = "embedding";

/// What an [`Embedder`] asks of its service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedRequest {
    /// The vector length of a preset's model.
    Dimension {
        /// The embedding preset.
        preset: String,
    },
    /// One vector per text.
    Batch {
        /// The embedding preset.
        preset: String,
        /// The texts to embed, in order.
        texts: Vec<String>,
    },
}

/// What the service answers.
#[derive(Debug, Clone, PartialEq)]
pub enum EmbedResponse {
    /// The vector length, answering [`EmbedRequest::Dimension`].
    Dimension(u16),
    /// One vector per text, in order, answering [`EmbedRequest::Batch`].
    Batch(Vec<Vec<f32>>),
}

/// An [`Embedder`] that sends each call to a [`tower::Service`] and blocks on a runtime for the
/// answer, so a scan thread waits for the service as it waits for a local model.
///
/// A failure of the service, a timeout or a shed call included, becomes a [`RetrievalError::Embed`],
/// which [`RetrievalError::retryable`] reports as retryable; the scan logs it and carries on. The service is cloned per call, so a layer's
/// state (a rate limit, a concurrency limit) is shared the way the layer shares it across clones.
///
/// The calls block: make them from a thread that is not a worker of the runtime `runtime` belongs to.
/// A scan runs on a blocking thread. `runtime` must be a multi-thread runtime: a current-thread
/// runtime is driven only by `Runtime::block_on`, which this embedder does not hold, so a call on
/// one would never see its timers or I/O advance.
pub struct ServiceEmbedder<S> {
    caller: Caller<S>,
}

impl<S> ServiceEmbedder<S> {
    /// An embedder over `service`, driven on `runtime`.
    ///
    /// # Errors
    ///
    /// Fails when `runtime` is a current-thread runtime, which a blocked `Handle::block_on` cannot drive.
    pub fn new(service: S, runtime: Handle) -> Result<Self, RetrievalError> {
        Ok(Self {
            caller: Caller::new(WHAT, service, runtime)?,
        })
    }
}

impl<S> ServiceEmbedder<S>
where
    S: Service<EmbedRequest, Response = EmbedResponse> + Clone,
    S::Error: Into<BoxError>,
{
    fn call(&self, request: EmbedRequest) -> Result<EmbedResponse, RetrievalError> {
        self.caller.call(WHAT, request)
    }
}

impl<S> Embedder for ServiceEmbedder<S>
where
    S: Service<EmbedRequest, Response = EmbedResponse> + Clone + Send,
    S::Error: Into<BoxError>,
{
    fn dim(&self, spec: &EmbedderSpec<'_>) -> Result<u16, RetrievalError> {
        match self.call(EmbedRequest::Dimension {
            preset: spec.preset.to_owned(),
        })? {
            EmbedResponse::Dimension(dim) => Ok(dim),
            EmbedResponse::Batch(_) => Err(RetrievalError::Embed(
                "the embedding service answered a dimension request with vectors".into(),
            )),
        }
    }

    fn model_id(&self, spec: &EmbedderSpec<'_>) -> String {
        spec.preset.to_owned()
    }

    fn embed_batch(&self, spec: &EmbedderSpec<'_>, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        let request = EmbedRequest::Batch {
            preset: spec.preset.to_owned(),
            texts: texts.iter().map(|text| (*text).to_owned()).collect(),
        };
        match self.call(request)? {
            EmbedResponse::Batch(vectors) if vectors.len() == texts.len() => Ok(vectors),
            EmbedResponse::Batch(vectors) => Err(RetrievalError::Embed(
                format!(
                    "the embedding service answered {} vectors for {} texts",
                    vectors.len(),
                    texts.len()
                )
                .into(),
            )),
            EmbedResponse::Dimension(_) => Err(RetrievalError::Embed(
                "the embedding service answered a batch request with a dimension".into(),
            )),
        }
    }
}
