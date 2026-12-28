//! `semantic`: the retrieval tier's vector computation and vector store as a basemind component
//! (ADR-0063, ADR-0065, #857, #854).
//!
//! The component answers two questions for the retrieval tier: what vectors does this batch of
//! texts have, and what does a dataset hold, rank or lose. The first is the embedding presets the
//! core knows — the same `xberg` crate, the same preset table, the same pooling, normalisation and
//! tokenizer limit — made out of process, so a core built without the embedding stack can still
//! embed once the component is installed.
//!
//! The second is the store itself. The helper owns the Lance datasets of the workspaces it serves:
//! eight operations carry the engine's whole `VectorBackend` trait — `VectorUpsert`,
//! `VectorSearch`, `VectorDelete`, `VectorStats`, `VectorPresent`, `VectorStamps`, `VectorClear`
//! and `VectorLexical` — and they address a dataset by the directory the core computes today, answered by
//! the engine's own store code ([`vector`]), so an index written by an earlier release opens
//! unchanged and nothing re-embeds. The core never holds a Lance type.
//!
//! The interface stays narrow: the helper answers vectors, never chunks, and it reads no file. A
//! batch's texts arrive in the request header, a batch's vectors in the frame body, and the only
//! paths it touches are the dataset directories it is told.
//!
//! Bit equality with the core's own embedding is promised for a dynamically quantized preset (the
//! `fast` one): xberg runs such a model one text at a time on both sides, so a text's vector cannot
//! depend on the rest of its batch. A preset that is not dynamically quantized is embedded in
//! batches whose padded width depends on the host's `[resources] embed_batch_size`, so the two
//! sides may differ in a vector's last bits; the engine's parity test pins the promised case.

use std::sync::OnceLock;

use basemind_component_protocol::{
    BasemindComponent, Capability, ComponentCallError, Describe, EmbedBatch, EmbedBatchResult, NerBatch, NerEntity,
    NerResult, PROTOCOL_VERSION, Request, RerankBatch, RerankHit, RerankResult, Response, TokenizeBatch,
    TokenizeResult, decode_request, encode_describe, encode_response,
};
use xberg::EmbeddingConfig;
use xberg::EmbeddingModelType;
use xberg::NerBackend as _;
use xberg::core::config::{RerankerConfig, RerankerModelType};
use xberg::embeddings::{EMBEDDING_PRESETS, EmbeddingBackend, EmbeddingPreset};
use xberg::types::entity::EntityCategory;

#[cfg(feature = "vector")]
pub mod vector;

/// The component id alef's manifest and the host's index both name.
pub const COMPONENT: &str = "semantic";

/// The engine id the host expects these vectors from: the embedding API the presets run on.
pub const ENGINE: &str = "xberg";

/// Where the reranker weights live, resolved the way the host resolves them so a warm cache is
/// shared: `BASEMIND_MODEL_CACHE_DIR`, else `HF_HUB_CACHE`, else `$HF_HOME/hub`.
fn model_cache_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("BASEMIND_MODEL_CACHE_DIR").filter(|value| !value.is_empty()) {
        return Some(dir.into());
    }
    if let Some(dir) = std::env::var_os("HF_HUB_CACHE").filter(|value| !value.is_empty()) {
        return Some(dir.into());
    }
    std::env::var_os("HF_HOME")
        .filter(|value| !value.is_empty())
        .map(|home| std::path::PathBuf::from(home).join("hub"))
}

/// The xberg release the component links, for the capability row. Informational: the host routes by
/// the component id, and alef's lock is what pins the build.
pub const ENGINE_VERSION: &str = "1.6.0";

/// The engine id the host expects the vector store to answer with: the local LanceDB datasets.
#[cfg(feature = "vector")]
pub const VECTOR_ENGINE: &str = "lancedb";

/// The LanceDB release the store operations run on, for the capability row, taken from the engine
/// that links it so the two cannot disagree.
#[cfg(feature = "vector")]
pub const VECTOR_ENGINE_VERSION: &str = basemind_engine::lance::LANCEDB_VERSION;

/// The vectors of one batch.
#[derive(Debug, Clone, PartialEq)]
pub struct Embedded {
    /// The model the vectors came from.
    pub model: String,
    /// The length of every vector.
    pub dimensions: u32,
    /// One vector per text, in request order.
    pub vectors: Vec<Vec<f32>>,
}

/// The preset `model` names, or the error the host records for the batch: the presets are a closed
/// table, so an unknown name is a configuration mistake rather than a failed call.
///
/// # Errors
///
/// The name is not in the preset table, or names a preset whose backend this component does not
/// link (the pure-Rust static tier, which runs no ONNX model).
pub fn preset(model: &str) -> Result<&'static EmbeddingPreset, String> {
    let preset = EMBEDDING_PRESETS
        .iter()
        .find(|preset| preset.name == model)
        .ok_or_else(|| {
            format!(
                "unknown embedding preset `{model}`; available: {}",
                EMBEDDING_PRESETS
                    .iter()
                    .map(|preset| preset.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    if preset.backend != EmbeddingBackend::Onnx {
        return Err(format!(
            "`{model}` is an xberg static-tier preset; this component links the ONNX backend only"
        ));
    }
    Ok(preset)
}

/// Embed `texts` with the preset `model` names, one vector per text in order.
///
/// An empty batch is answered without touching the model: nothing to embed is not an error, and the
/// answer states the model's dimension so the host can check it.
///
/// # Errors
///
/// The preset is unknown or not covered ([`preset`]), a text is empty (xberg refuses one), or the
/// model could not be loaded or run. The message is what the host records and logs before embedding
/// the batch in process.
pub fn embed(model: &str, texts: &[&str]) -> Result<Embedded, String> {
    let preset = preset(model)?;
    let dimensions = u32::try_from(preset.dimensions).map_err(|_| {
        format!(
            "`{model}` declares {} dimensions, more than a call can report",
            preset.dimensions
        )
    })?;
    if let Some(position) = texts.iter().position(|text| text.is_empty()) {
        return Err(format!(
            "text {} of the batch is empty; every text must hold something",
            position + 1
        ));
    }
    if texts.is_empty() {
        return Ok(Embedded {
            model: model.to_string(),
            dimensions,
            vectors: Vec::new(),
        });
    }
    // The host applies any query prefix before sending the batch.
    let (vectors, _) = xberg::embeddings::embed_texts_with_usage(texts, &config(model), xberg::EmbedRole::Raw)
        .map_err(|error| format!("embedding `{model}`: {error}"))?;
    if vectors.len() != texts.len() {
        return Err(format!(
            "`{model}` answered {} vectors for {} texts",
            vectors.len(),
            texts.len()
        ));
    }
    if let Some(vector) = vectors.iter().find(|vector| vector.len() != dimensions as usize) {
        return Err(format!(
            "`{model}` answered a vector of {} dimensions, not the preset's {dimensions}",
            vector.len()
        ));
    }
    Ok(Embedded {
        model: model.to_string(),
        dimensions,
        vectors,
    })
}

/// The embedding settings the component asks xberg for: the core's own, minus the two the helper
/// cannot know.
///
/// `normalize` is what the core asks for, and the preset table decides pooling and tokenization
/// limit, so those cannot drift. The execution provider is the CPU one, which is the core's default
/// and the one its vectors are promised against: a host that configures CoreML, CUDA or TensorRT in
/// `[resources] onnx_provider` gets this component's CPU vectors, so the two are not promised to
/// agree bit for bit in that configuration. `cache_dir` is xberg's own discovery
/// (`HF_HUB_CACHE`/`HF_HOME`/platform default) because the helper does not read basemind's config;
/// it decides where the weights are read from, not what they compute.
fn config(model: &str) -> EmbeddingConfig {
    EmbeddingConfig {
        model: EmbeddingModelType::Preset {
            name: model.to_string(),
        },
        normalize: true,
        // xberg's own default; a dynamically quantized model runs one text per call whatever this
        // says, which is what makes the promised parity independent of both ends' batch shape.
        batch_size: 0,
        show_download_progress: false,
        cache_dir: None,
        acceleration: Some(xberg::AccelerationConfig {
            provider: xberg::core::config::ExecutionProviderType::Cpu,
            device_id: 0,
        }),
        embed_timeout_secs: 60,
        max_sequence_length: None,
        dimensions: None,
    }
}

/// The blocking runtime xberg's NER backend runs on. Built once for the life of the helper.
fn runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("the NER runtime could not start: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// The lowercase category string the core's blobs store.
fn category_str(category: EntityCategory) -> String {
    use EntityCategory::*;
    match category {
        Person => "person".to_string(),
        Organization => "organization".to_string(),
        Location => "location".to_string(),
        Date => "date".to_string(),
        Time => "time".to_string(),
        Money => "money".to_string(),
        Percent => "percent".to_string(),
        Email => "email".to_string(),
        Phone => "phone".to_string(),
        Url => "url".to_string(),
        Custom(name) => name,
        _ => "unknown".to_string(),
    }
}

/// Extract entities from `text` with xberg's ONNX GLiNER backend, the same backend and labels the
/// core's `documents-ner` tier runs in process (#854).
///
/// An empty or blank text answers no entities without loading a model, so the model download is
/// only paid when a document has something to recognise.
///
/// # Errors
///
/// An unknown model name, a model that could not be downloaded or loaded, or inference failure.
pub fn ner(
    text: &str,
    model: Option<&str>,
    categories: &[String],
    custom_labels: &[String],
) -> Result<Vec<NerEntity>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let categories: Vec<EntityCategory> = categories.iter().cloned().map(EntityCategory::from).collect();
    let runtime = runtime()?;
    let backend = runtime
        .block_on(xberg::text::ner::gline::get_or_init_backend(model, None, None))
        .map_err(|error| match model {
            Some(model) => format!("loading the NER model `{model}`: {error}"),
            None => format!("loading the default NER model: {error}"),
        })?;
    let entities = runtime
        .block_on(backend.detect_with_custom(text, &categories, custom_labels))
        .map_err(|error| format!("running named-entity recognition: {error}"))?;
    Ok(entities
        .into_iter()
        .map(|entity| NerEntity {
            text: entity.text,
            category: category_str(entity.category),
            start: entity.start,
            end: entity.end,
            confidence: entity.confidence,
        })
        .collect())
}

/// Count o200k tokens for each text, one count per text in request order, with the same xberg
/// tokenizer the core's `tokenizer` feature calls (#854).
///
/// # Errors
///
/// None today: xberg falls back to its word estimate when the tokenizer is offline, exactly as the
/// core's in-process path does.
pub fn tokenize(texts: &[&str]) -> Result<Vec<u64>, String> {
    Ok(texts
        .iter()
        .map(|text| xberg::chunking::count_tokens(text, None) as u64)
        .collect())
}

/// The `semantic` component.
#[derive(Default)]
pub struct SemanticComponent {
    /// The datasets this helper has opened, kept for the life of the process (ADR-0065 rule 1).
    #[cfg(feature = "vector")]
    stores: vector::Stores,
}

impl SemanticComponent {
    /// A component with nothing to configure: the model and the texts arrive with each batch, and a
    /// dataset with each vector operation.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Score `batch.documents` against `batch.query` with the preset `batch.model`, best first.
    ///
    /// An unknown preset is refused before a model is touched, so a typo cannot start a download;
    /// an empty document list is a well-formed batch with no hits.
    fn rerank_batch(&self, batch: &RerankBatch) -> Result<RerankResult, String> {
        if batch.engine != ENGINE {
            return Err(format!(
                "reranking with `{}`: this component answers `{ENGINE}`",
                batch.engine
            ));
        }
        if batch.query.trim().is_empty() {
            return Err("a rerank batch needs a non-empty query".to_string());
        }
        if batch.documents.is_empty() {
            return Ok(RerankResult {
                model: batch.model.clone(),
                hits: Vec::new(),
                reads: Vec::new(),
            });
        }
        if xberg::get_reranker_preset(&batch.model).is_none() {
            return Err(format!("unknown reranker preset `{}`", batch.model));
        }
        let config = RerankerConfig {
            model: RerankerModelType::Preset {
                name: batch.model.clone(),
            },
            top_k: (batch.top > 0).then_some(batch.top as usize),
            cache_dir: model_cache_dir(),
            ..Default::default()
        };
        let scored = xberg::rerank(batch.query.clone(), &batch.documents, &config)
            .map_err(|error| format!("reranking with `{}`: {error}", batch.model))?;
        let hits = scored
            .into_iter()
            .map(|hit| RerankHit {
                index: u32::try_from(hit.index).unwrap_or(u32::MAX),
                score: hit.score,
            })
            .collect();
        Ok(RerankResult {
            model: batch.model.clone(),
            hits,
            reads: Vec::new(),
        })
    }

    /// One embedding batch: the vectors, or the reason the whole batch failed.
    fn embed_batch(&self, batch: &EmbedBatch) -> Result<EmbedBatchResult, String> {
        let texts: Vec<&str> = batch.texts.iter().map(String::as_str).collect();
        let embedded = embed(&batch.model, &texts)?;
        Ok(EmbedBatchResult {
            model: embedded.model,
            dimensions: embedded.dimensions,
            vectors: embedded.vectors,
            // Every text travels in the header; the helper reads nothing outside its batch.
            reads: Vec::new(),
        })
    }

    /// One NER batch: the entities of the document text.
    fn ner_batch(&self, batch: &NerBatch) -> Result<NerResult, String> {
        if batch.engine != ENGINE {
            return Err(format!(
                "named-entity recognition with `{}`: this component answers `{ENGINE}`",
                batch.engine
            ));
        }
        let entities = ner(
            &batch.text,
            batch.model.as_deref(),
            &batch.categories,
            &batch.custom_labels,
        )?;
        Ok(NerResult {
            model: batch.model.clone(),
            entities,
            reads: Vec::new(),
        })
    }

    /// One tokenize batch: one o200k count per text.
    fn tokenize_batch(&self, batch: &TokenizeBatch) -> Result<TokenizeResult, String> {
        if batch.engine != ENGINE {
            return Err(format!(
                "token counting with `{}`: this component answers `{ENGINE}`",
                batch.engine
            ));
        }
        let texts: Vec<&str> = batch.texts.iter().map(String::as_str).collect();
        Ok(TokenizeResult {
            counts: tokenize(&texts)?,
            reads: Vec::new(),
        })
    }
}

impl BasemindComponent for SemanticComponent {
    fn describe(&self) -> Result<Vec<u8>, ComponentCallError> {
        let describe = Describe {
            component: COMPONENT.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            // Alef's manifest does not carry a content hash; the host compares this with its
            // companion index (ADR-0063), which the release pipeline fills in.
            input_hash: String::new(),
            protocol: PROTOCOL_VERSION,
            capabilities: {
                // `mut` is used only when the `vector` feature adds a capability.
                #[cfg_attr(not(feature = "vector"), allow(unused_mut))]
                let mut capabilities = vec![Capability {
                    capability: "embed".to_string(),
                    // Not language-scoped: the capability covers every text the retrieval tier hands
                    // over, and a host routes to it by the preset its configuration selects.
                    languages: Vec::new(),
                    engine: ENGINE.to_string(),
                    engine_version: ENGINE_VERSION.to_string(),
                }];
                #[cfg(feature = "vector")]
                capabilities.push(Capability {
                    capability: "vector".to_string(),
                    // Not language-scoped: the datasets it owns are the code, document and memory
                    // ones, and a host routes by the dataset its operation names.
                    languages: Vec::new(),
                    engine: VECTOR_ENGINE.to_string(),
                    engine_version: VECTOR_ENGINE_VERSION.to_string(),
                });
                capabilities.push(Capability {
                    capability: "ner".to_string(),
                    languages: Vec::new(),
                    engine: ENGINE.to_string(),
                    engine_version: ENGINE_VERSION.to_string(),
                });
                capabilities.push(Capability {
                    capability: "tokenize".to_string(),
                    languages: Vec::new(),
                    engine: ENGINE.to_string(),
                    engine_version: ENGINE_VERSION.to_string(),
                });
                capabilities
            },
        };
        encode_describe(&describe).map_err(|error| ComponentCallError::new(error.to_string()))
    }

    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError> {
        let request = decode_request(header).map_err(|error| ComponentCallError::new(error.to_string()))?;
        let response = match request {
            // A semantic helper has no session state and no corpus to replace; the shared
            // conformance suite sends `Index`, and an empty corpus is what it already has.
            Request::Configure(_) => Response::Configured,
            Request::Index(_) => Response::Indexed,
            Request::Embed(batch) => {
                if !body.is_empty() {
                    return Err(ComponentCallError::new(format!(
                        "an embedding batch carries its texts in the header; {} body bytes accompanied it",
                        body.len()
                    )));
                }
                Response::Embedded(self.embed_batch(&batch).map_err(ComponentCallError::new)?)
            }
            Request::Rerank(batch) => {
                if !body.is_empty() {
                    return Err(ComponentCallError::new(format!(
                        "a rerank batch carries its documents in the header; {} body bytes accompanied it",
                        body.len()
                    )));
                }
                Response::Reranked(self.rerank_batch(&batch).map_err(ComponentCallError::new)?)
            }
            Request::Ner(batch) => {
                if !body.is_empty() {
                    return Err(ComponentCallError::new(format!(
                        "a NER batch carries its text in the header; {} body bytes accompanied it",
                        body.len()
                    )));
                }
                Response::Nered(self.ner_batch(&batch).map_err(ComponentCallError::new)?)
            }
            Request::Tokenize(batch) => {
                if !body.is_empty() {
                    return Err(ComponentCallError::new(format!(
                        "a tokenize batch carries its texts in the header; {} body bytes accompanied it",
                        body.len()
                    )));
                }
                Response::Tokenized(self.tokenize_batch(&batch).map_err(ComponentCallError::new)?)
            }
            Request::Resolve(_) | Request::ResolveModule(_) => {
                return Err(ComponentCallError::new(
                    "semantic answers embedding batches, not import resolution",
                ));
            }
            Request::Extract(_) => {
                return Err(ComponentCallError::new(
                    "semantic answers embedding batches, not document text",
                ));
            }
            // Protocol 6's vector-store operations (ADR-0065): the datasets are the helper's, and
            // each one is answered by the engine's own store code over the directory the wire names.
            #[cfg(feature = "vector")]
            Request::VectorUpsert(batch) => {
                Response::VectorUpserted(vector::upsert(&self.stores, &batch, body).map_err(ComponentCallError::new)?)
            }
            #[cfg(feature = "vector")]
            Request::VectorSearch(search) => {
                Response::VectorSearched(vector::search(&self.stores, &search, body).map_err(ComponentCallError::new)?)
            }
            #[cfg(feature = "vector")]
            Request::VectorDelete(delete) => {
                refuse_body(body, "a vector delete carries its keys and filter in the header")?;
                Response::VectorDeleted(vector::delete(&self.stores, &delete).map_err(ComponentCallError::new)?)
            }
            #[cfg(feature = "vector")]
            Request::VectorStats(stats) => {
                refuse_body(body, "a vector stats call carries its dataset in the header")?;
                Response::VectorStated(vector::stats(&self.stores, &stats).map_err(ComponentCallError::new)?)
            }
            // Protocol 7's three reads: the rest of the engine's `VectorBackend` trait, so the core
            // can select this helper as its backend rather than only a store behind it (ADR-0065).
            #[cfg(feature = "vector")]
            Request::VectorPresent(present) => {
                refuse_body(body, "a vector present call carries its keys in the header")?;
                Response::VectorPresented(vector::present(&self.stores, &present).map_err(ComponentCallError::new)?)
            }
            #[cfg(feature = "vector")]
            Request::VectorStamps(stamps) => {
                refuse_body(body, "a vector stamps call carries its keys in the header")?;
                Response::VectorStamped(vector::stamps(&self.stores, &stamps).map_err(ComponentCallError::new)?)
            }
            #[cfg(feature = "vector")]
            Request::VectorClear(clear) => {
                refuse_body(body, "a vector clear carries its filter in the header")?;
                Response::VectorCleared(vector::clear(&self.stores, &clear).map_err(ComponentCallError::new)?)
            }
            // Protocol 8's lexical lane: the engine's BM25 ranking over the document store, so a
            // helper backend answers the same rankings the in-process backend does (ADR-0065).
            #[cfg(feature = "vector")]
            Request::VectorLexical(lexical) => {
                refuse_body(body, "a vector lexical call carries its text and filter in the header")?;
                Response::VectorLexed(vector::lexical(&self.stores, &lexical).map_err(ComponentCallError::new)?)
            }
            #[cfg(not(feature = "vector"))]
            Request::VectorUpsert(_)
            | Request::VectorSearch(_)
            | Request::VectorDelete(_)
            | Request::VectorStats(_)
            | Request::VectorPresent(_)
            | Request::VectorStamps(_)
            | Request::VectorClear(_)
            | Request::VectorLexical(_) => {
                return Err(ComponentCallError::new(
                    "this semantic build answers embedding batches, not vector-store operations",
                ));
            }
            Request::Shutdown => Response::ShuttingDown,
        };
        encode_response(&response).map_err(|error| ComponentCallError::new(error.to_string()))
    }
}

/// Refuse bytes beside a request whose arguments are all in its header, naming what the request
/// carries instead: a body a request does not read is a host mistake that would otherwise pass
/// silently.
#[cfg(feature = "vector")]
fn refuse_body(body: &[u8], what: &str) -> Result<(), ComponentCallError> {
    if body.is_empty() {
        return Ok(());
    }
    Err(ComponentCallError::new(format!(
        "{what}; {} body bytes accompanied it",
        body.len()
    )))
}

/// Serve this process's stdin and stdout until alef closes the connection.
///
/// # Errors
///
/// The sidecar error when the manifest beside the executable is missing, a frame is malformed, or
/// the host closes the stream. `main` prints it and exits nonzero.
pub fn serve() -> Result<(), basemind_component_protocol::producer::ServeError> {
    basemind_component_protocol::producer::serve_stdio(&SemanticComponent::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preset this build does not know is refused before a model is touched, so a typo in a
    /// configuration cannot start a download.
    #[test]
    fn an_unknown_reranker_preset_is_refused_before_a_model_load() {
        let component = SemanticComponent::new();
        let batch = RerankBatch {
            config_id: 0,
            engine: ENGINE.to_string(),
            model: "no-such-preset".to_string(),
            query: "retry".to_string(),
            documents: vec!["a passage".to_string()],
            top: 1,
        };
        let error = component
            .rerank_batch(&batch)
            .expect_err("an unknown preset is refused");
        assert!(error.contains("no-such-preset"), "{error}");
    }

    /// Nothing to score is a well-formed batch, not an error, and the preset is echoed.
    #[test]
    fn an_empty_rerank_batch_answers_no_hits() {
        let component = SemanticComponent::new();
        let batch = RerankBatch {
            config_id: 0,
            engine: ENGINE.to_string(),
            model: "balanced".to_string(),
            query: "retry".to_string(),
            documents: Vec::new(),
            top: 5,
        };
        let answer = component.rerank_batch(&batch).expect("an empty batch answers");
        assert!(answer.hits.is_empty());
        assert_eq!(answer.model, "balanced");
    }

    /// A batch for another engine is refused rather than scored with xberg's.
    #[test]
    fn a_rerank_batch_for_another_engine_is_refused() {
        let component = SemanticComponent::new();
        let batch = RerankBatch {
            config_id: 0,
            engine: "ort".to_string(),
            model: "balanced".to_string(),
            query: "retry".to_string(),
            documents: vec!["a passage".to_string()],
            top: 1,
        };
        assert!(component.rerank_batch(&batch).is_err());
    }
}
