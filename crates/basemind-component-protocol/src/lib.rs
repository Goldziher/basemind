//! Language-neutral wire protocol between the basemind core and its components.
//!
//! A component exposes `describe() -> bytes` and `call(header, body) -> bytes`. Both are fallible:
//! a component that cannot describe itself or rejects a call reports an error, never a panic
//! across the boundary. The header is a MessagePack-encoded [`Request`] (named maps, so the
//! published schema is the wire and a field can be added compatibly, see [`encode_request`]); file
//! content travels in the separate `body` slice and a request carries offsets and lengths into it,
//! so the host copies no file bytes into the header. The reply is a MessagePack-encoded
//! [`Response`], named too.
//!
//! The framed transport, packaging, lock, cache and signature verification are alef's
//! (`alef-component-runtime`); this crate is the vocabulary the two ends exchange over it. A
//! component is an executable sidecar: [`sidecar::pack_call`] carries a request header and its raw
//! file body in one alef `invoke_bytes` payload, because alef's protocol frames a single payload
//! and has no notification channel. The sidecar's frame loop is [`producer::serve_stdio`], which
//! answers alef's handshake from the verified manifest and dispatches to a [`BasemindComponent`].
//! It has no dependency on basemind's engine or store, so a component crate links only this and
//! alef.
//!
//! A JSON Schema of every message is committed at `schemas/component-protocol.json` for non-Rust
//! implementers, generated with the `schemars` feature (ADR-0063).

mod codec;
pub mod producer;
pub mod sidecar;
mod vector;
mod wire;

pub use codec::{
    ProtocolError, decode_describe, decode_request, decode_response, encode_describe, encode_request, encode_response,
};
pub use vector::{
    VectorBodyError, VectorClear, VectorCleared, VectorDelete, VectorDeleteResult, VectorFilter, VectorHit,
    VectorLexed, VectorLexical, VectorMetadata, VectorPresent, VectorPresented, VectorRow, VectorSearch,
    VectorSearchResult, VectorSpan, VectorStamp, VectorStamped, VectorStamps, VectorStats, VectorStatsResult,
    VectorStore, VectorStoreRef, VectorUpsert, VectorUpsertResult, encode_vectors,
};
pub use wire::{
    BatchFile, Capability, ComponentCallError, Configure, Describe, EmbedBatch, EmbedBatchResult, ExtractBatch,
    ExtractBatchResult, ExtractOutcome, ExtractedChunk, ExtractedDocument, ExtractedEntity, ExtractedKeyword,
    ExtractedLanguage, FileOutcome, ModuleBatch, ModuleBatchResult, ModuleIndex, ModuleItem, NerBatch, NerEntity,
    NerResult, ProbeClass, ProbeRecord, ProbeSeen, Request, RerankBatch, RerankHit, RerankResult, ResolveBatch,
    ResolveBatchResult, Response, TokenizeBatch, TokenizeResult, WireEngine, WireExportEdge, WireFileFacts,
    WireImportEdge, WireNamedReexport, WireReexportEdge, WireResolvedEdge, content_digest, link_digest, listing_digest,
};

/// Version of this protocol; bumped on any incompatible change to the messages.
///
/// 2 adds [`Request::Index`], [`Request::ResolveModule`] and their answers: the corpus and the
/// lookups the cross-file stitch asks, which a per-file resolver cannot answer. 3 adds
/// [`Request::Extract`] and [`Response::Extracted`]: the document tier's text extraction, which a
/// helper carries when the core is built without the extraction stack. 4 adds [`Request::Embed`]
/// and [`Response::Embedded`]: the retrieval tier's vector computation, which a helper carries when
/// the core is built without the embedding stack. 5 replaces the extracted text with the whole
/// [`ExtractedDocument`]: the chunks and enrichment a helper computes so a core without the
/// extraction stack stores what the helper answered instead of re-deriving it. 6 adds
/// [`Request::VectorUpsert`], [`Request::VectorSearch`], [`Request::VectorDelete`] and
/// [`Request::VectorStats`] with their answers: the vector-store operations a `semantic` helper
/// executes against the datasets it owns, so the core never holds a Lance type (ADR-0065). 7 adds
/// [`Request::VectorPresent`], [`Request::VectorStamps`] and [`Request::VectorClear`] with their
/// answers: the three reads the engine's `VectorBackend` trait has beyond 6's four, so the helper
/// can serve as the core's backend rather than only a store behind it (ADR-0065). 8 adds
/// [`Request::VectorLexical`] and [`Response::VectorLexed`]: the document store's BM25 lane, the
/// last operation the trait has, so a helper backend produces identical rankings and not only
/// identical rows (ADR-0065, #854). 9 adds the page range to [`ExtractedChunk`]: the paged
/// formats' chunks carry the page they cover, so a helper's blob matches the built-in path's for
/// PDF and Office documents (#855). 10 adds [`Request::Rerank`] and [`Response::Reranked`]: the
/// cross-encoder scores of a search's fused documents, so the retrieval tier's rerank stage can run
/// in a `semantic` helper instead of the core (#854). 11 adds [`Request::Ner`] and
/// [`Request::Tokenize`] with their answers: named-entity recognition and o200k token counting, the
/// two remaining parts of the retrieval stack a `semantic` helper answers (#854).
pub const PROTOCOL_VERSION: u16 = 11;

/// The Rust side of the contract: a component implements it, and the host reaches it through
/// alef's `invoke_bytes` methods ([`sidecar::METHOD_DESCRIBE`], [`sidecar::METHOD_CALL`]).
///
/// Alef generates no producer crate for an executable sidecar (that codegen is for Rust cdylibs),
/// so the sidecar's frame loop and dispatch are basemind's SDK on top of alef's stdio helpers
/// (ADR-0063). Both methods are synchronous and fallible. The runner is CPU-bound and owns its own
/// rayon pool; the host never calls a component from its async reactor.
pub trait BasemindComponent: Send + Sync {
    /// The component's self-description (identity, version, protocol version, capabilities),
    /// encoded with [`encode_describe`].
    fn describe(&self) -> Result<Vec<u8>, ComponentCallError>;

    /// One call: `header` is an encoded [`Request`], `body` the raw bytes its file offsets index.
    /// Returns an encoded [`Response`].
    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError>;
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "roundtrip_tests.rs"]
mod roundtrip_tests;

/// The JSON Schema of this protocol, pretty-printed with a trailing newline.
///
/// Behind the `schemars` feature: the released core does not publish the schema, so it does not
/// link schemars for it. `tests/schema.rs` keeps the committed copy in step.
#[cfg(feature = "schemars")]
pub fn json_schema() -> String {
    let schema = schemars::schema_for!(wire::ProtocolSchema);
    let mut out = serde_json::to_string_pretty(&schema).expect("a schema is always serializable");
    out.push('\n');
    out
}
