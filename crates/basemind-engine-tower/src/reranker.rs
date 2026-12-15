//! A [`Reranker`] over a [`tower::Service`].

use std::fmt;

use basemind_engine::rerank_seam::{RerankControl, Reranker};
use basemind_engine::scan_retrieval::RetrievalError;
use tokio::runtime::Handle;
use tower::Service;

use crate::caller::Caller;
use crate::classify::BoxError;

const WHAT: &str = "rerank";

/// What a [`Reranker`] asks of its service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerankRequest {
    /// The query the documents are scored against.
    pub query: String,
    /// The candidate texts, in the order their indexes refer to.
    pub docs: Vec<String>,
    /// How many of the best documents to answer.
    pub top: usize,
}

/// What the service answers: `(index into docs, score)` for at most `top` documents, best first.
#[derive(Debug, Clone, PartialEq)]
pub struct RerankResponse(pub Vec<(usize, f32)>);

/// A [`Reranker`] that sends each call to a [`tower::Service`] and blocks on a runtime for the
/// answer, the way [`ServiceEmbedder`](crate::ServiceEmbedder) does.
///
/// A failure of the service, a timeout or a shed call included, becomes a
/// [`RetrievalError::Embed`], so the search reports its rerank lane as unavailable and keeps its
/// fused order. An answer that names a document outside the request, or more than `top`, is refused.
/// `runtime` must be a multi-thread runtime, and the calls must not be made from one of its workers.
pub struct ServiceReranker<S> {
    caller: Caller<S>,
}

impl<S> ServiceReranker<S> {
    /// A reranker over `service`, driven on `runtime`.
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

impl<S> fmt::Debug for ServiceReranker<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceReranker").finish_non_exhaustive()
    }
}

impl<S> Reranker for ServiceReranker<S>
where
    S: Service<RerankRequest, Response = RerankResponse> + Clone + Send,
    S::Error: Into<BoxError>,
{
    fn rerank(
        &self,
        query: &str,
        docs: &[&str],
        top: usize,
        control: &RerankControl<'_>,
    ) -> Result<Vec<(usize, f32)>, RetrievalError> {
        control.check()?;
        let request = RerankRequest {
            query: query.to_owned(),
            docs: docs.iter().map(|doc| (*doc).to_owned()).collect(),
            top,
        };
        let RerankResponse(ranked) = self.caller.call(WHAT, request)?;
        if ranked.len() > top {
            return Err(RetrievalError::Embed(
                format!(
                    "the rerank service answered {} documents for a top of {top}",
                    ranked.len()
                )
                .into(),
            ));
        }
        if let Some((index, _)) = ranked.iter().find(|(index, _)| *index >= docs.len()) {
            return Err(RetrievalError::Embed(
                format!("the rerank service named document {index} of {}", docs.len()).into(),
            ));
        }
        Ok(ranked)
    }
}

#[cfg(test)]
#[path = "reranker_tests.rs"]
mod tests;
