//! `tower` adapters for `basemind-engine`.
//!
//! The engine's seams are synchronous traits and its crate names no async runtime (ADR-0039). A seam
//! that is a request and a response over a network (an embedding model behind a service) gains
//! timeout, retry, rate limit, concurrency limit, load shedding and metrics from `tower` layers; this
//! crate adapts such a [`tower::Service`] to the engine's trait, so the layers are the host's choice
//! and no layer is required to use the engine.
//!
//! [`ServiceEmbedder`] is the first adapter.

mod embedder;

pub use embedder::{BoxError, EmbedRequest, EmbedResponse, RETRYABLE_PREFIX, ServiceEmbedder, is_retryable};

#[cfg(test)]
mod embedder_tests;
