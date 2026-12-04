//! An [`Embedder`] over a [`tower::Service`].

use std::sync::{Mutex, PoisonError};

use basemind_engine::scan_retrieval::{Embedder, EmbedderSpec, RetrievalError};
use tokio::runtime::{Handle, RuntimeFlavor};
use tower::{Service, ServiceExt};

/// The error type a service's own error converts into.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Starts the message of a [`RetrievalError`] a retry may clear: the service timed out or shed the
/// call. Test for it with [`is_retryable`].
pub const RETRYABLE_PREFIX: &str = "retryable: ";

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

/// Whether a retrieval failure came from a timeout or an overloaded service: a later call may succeed.
pub fn is_retryable(error: &RetrievalError) -> bool {
    error.to_string().contains(RETRYABLE_PREFIX)
}

/// An [`Embedder`] that sends each call to a [`tower::Service`] and blocks on a runtime for the
/// answer, so a scan thread waits for the service as it waits for a local model.
///
/// A timeout or load-shed error of the service becomes a [retryable](is_retryable)
/// [`RetrievalError`]; the scan logs it and carries on. The service is cloned per call, so a layer's
/// state (a rate limit, a concurrency limit) is shared the way the layer shares it across clones.
///
/// The calls block: make them from a thread that is not a worker of the runtime `runtime` belongs to.
/// A scan runs on a blocking thread. `runtime` must be a multi-thread runtime: a current-thread
/// runtime is driven only by `Runtime::block_on`, which this embedder does not hold, so a call on
/// one would never see its timers or I/O advance.
pub struct ServiceEmbedder<S> {
    service: Mutex<S>,
    runtime: Handle,
}

impl<S> ServiceEmbedder<S> {
    /// An embedder over `service`, driven on `runtime`.
    ///
    /// # Errors
    ///
    /// Fails when `runtime` is a current-thread runtime, which a blocked `Handle::block_on` cannot drive.
    pub fn new(service: S, runtime: Handle) -> Result<Self, RetrievalError> {
        if runtime.runtime_flavor() == RuntimeFlavor::CurrentThread {
            return Err(RetrievalError::ModelUnavailable(
                "the embedding service needs a multi-thread runtime: a current-thread runtime is not driven while a call blocks"
                    .to_owned(),
            ));
        }
        Ok(Self {
            service: Mutex::new(service),
            runtime,
        })
    }
}

impl<S> ServiceEmbedder<S>
where
    S: Service<EmbedRequest, Response = EmbedResponse> + Clone,
    S::Error: Into<BoxError>,
{
    fn call(&self, request: EmbedRequest) -> Result<EmbedResponse, RetrievalError> {
        let service = self.service.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.runtime
            .block_on(service.oneshot(request))
            .map_err(|error| classify(error.into()))
    }
}

/// The retrieval failure a service error is: retryable when `tower` timed the call out or shed it.
fn classify(error: BoxError) -> RetrievalError {
    if error.is::<tower::timeout::error::Elapsed>() {
        return RetrievalError::Embed(format!("{RETRYABLE_PREFIX}the embedding service timed out").into());
    }
    if error.is::<tower::load_shed::error::Overloaded>() {
        return RetrievalError::Embed(format!("{RETRYABLE_PREFIX}the embedding service is overloaded").into());
    }
    RetrievalError::Embed(format!("the embedding service failed: {error}").into())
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
