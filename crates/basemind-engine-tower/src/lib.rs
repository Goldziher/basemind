//! `tower` adapters for `basemind-engine`.
//!
//! The engine's seams are synchronous traits and its crate names no async runtime (ADR-0039). A seam
//! that is a request and a response over a network (an embedding or rerank model behind a service)
//! gains timeout, retry, rate limit, concurrency limit, load shedding and metrics from `tower`
//! layers; this crate adapts such a [`tower::Service`] to the engine's trait, so the layers are the
//! host's choice and no layer is required to use the engine.
//!
//! - [`ServiceEmbedder`] adapts an embedding service to `Embedder`.
//! - [`ServiceReranker`] adapts a rerank service to `Reranker`.
//! - [`EngineService`] goes the other way: the engine's operations as a service, with
//!   [`DeadlineLayer`] to bound a call.
//!
//! A failed or timed-out model service is a [`RetrievalError::Embed`](basemind_engine::scan_retrieval::RetrievalError),
//! which `RetrievalError::retryable` reports as retryable.

mod caller;
mod classify;
mod embedder;
mod reranker;
mod service;

pub use classify::BoxError;
pub use embedder::{EmbedRequest, EmbedResponse, ServiceEmbedder};
pub use reranker::{RerankRequest, RerankResponse, ServiceReranker};
pub use service::{Deadline, DeadlineLayer, EngineCall, EngineFuture, EngineService, EngineServiceError};

#[cfg(test)]
mod embedder_tests;
