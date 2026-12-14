//! The embedding preset table: the model a preset name names, the key a stored vector is stamped
//! with, its dimension, and the prefix a query takes.
//!
//! It is metadata only — xberg's `embedding-presets` feature, no ONNX Runtime — so a build that
//! embeds through a `semantic` component can still name the space it writes rows under (ADR-0064).
//! The in-process embedder that runs the model lives in `crate::embeddings`, which is gated on
//! `intelligence`.

use std::borrow::Cow;

use xberg::embeddings::EMBEDDING_PRESETS;
use xberg::{EmbeddingConfig, EmbeddingModelType};

use crate::scan_retrieval::RetrievalError;

/// The identity of `preset`'s model, stamped on every stored vector and naming the vector stores:
/// the preset name, then a digest of what xberg loads for it (repository, file, sibling files,
/// pooling, dimension, backend, query prefix). An xberg release that points a preset name at
/// another model changes the digest, so vectors of the old model are re-embedded instead of being
/// mixed with the new one's. A static-tier preset (see [`crate::static_tier`]) is keyed by its backend
/// identity and version, so a change to the vector table re-embeds the same way. An unknown preset is
/// its own name.
pub fn model_key(preset: &str) -> Cow<'static, str> {
    if let Some(key) = crate::static_tier::tier_key(preset) {
        return Cow::Owned(key);
    }
    static KEYS: std::sync::OnceLock<ahash::AHashMap<String, String>> = std::sync::OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        EMBEDDING_PRESETS
            .iter()
            .map(|p| {
                let identity = format!(
                    "{}\0{}\0{:?}\0{}\0{}\0{:?}\0{:?}",
                    p.model_repo, p.model_file, p.additional_files, p.pooling, p.dimensions, p.backend, p.query_prefix
                );
                let digest = crate::hashing::hash_bytes(identity.as_bytes());
                let hex = crate::hashing::hex_buf(&digest);
                (
                    p.name.clone(),
                    format!("{}@{}", p.name, &crate::hashing::hex_str(&hex)[..12]),
                )
            })
            .collect()
    });
    match keys.get(preset) {
        Some(key) => Cow::Borrowed(key.as_str()),
        None => Cow::Owned(preset.to_string()),
    }
}

/// Vector length of `preset`: the static tier's own table first, then the preset metadata. No model
/// is loaded and no config is built.
///
/// # Errors
///
/// The preset is unknown, or its declared dimension does not fit a `u16`. Both are configuration
/// errors, not transient ones.
pub fn preset_dimension(preset: &str) -> Result<u16, String> {
    if let Some(backend) = crate::static_tier::backend_for(preset) {
        return Ok(backend.dim());
    }
    let meta = EMBEDDING_PRESETS.iter().find(|p| p.name == preset).ok_or_else(|| {
        format!(
            "unknown embedding preset '{preset}'; available: {}",
            EMBEDDING_PRESETS
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    u16::try_from(meta.dimensions).map_err(|_| format!("preset '{preset}' dimension {} exceeds u16", meta.dimensions))
}

/// [`preset_dimension`] as a retrieval failure: a preset that does not exist is unavailable (retrying
/// the same call cannot clear it).
///
/// # Errors
///
/// [`RetrievalError::ModelUnavailable`] for an unknown preset or one whose dimension does not fit.
pub fn known_preset_dimension(preset: &str) -> Result<u16, RetrievalError> {
    preset_dimension(preset).map_err(RetrievalError::ModelUnavailable)
}

/// Prepend `prefix` to `query`, once: a text already carrying it is left as it is. An empty prefix
/// leaves the query alone.
#[must_use]
pub fn with_query_prefix(prefix: Option<&str>, query: &str) -> String {
    match prefix {
        Some(prefix) if !prefix.is_empty() && !query.starts_with(prefix) => format!("{prefix}{query}"),
        _ => query.to_string(),
    }
}

/// The prefix a query takes before it is embedded under `preset`, when the preset declares one.
#[must_use]
pub fn query_prefix(preset: &str) -> Option<String> {
    xberg::embeddings::embedding_query_prefix(&config(preset)).filter(|prefix| !prefix.is_empty())
}

/// The xberg config that names `preset`: enough to resolve its metadata, with nothing that would load
/// the model.
fn config(preset: &str) -> EmbeddingConfig {
    EmbeddingConfig {
        model: EmbeddingModelType::Preset {
            name: preset.to_string(),
        },
        ..EmbeddingConfig::default()
    }
}

#[cfg(test)]
#[path = "embed_presets_tests.rs"]
mod tests;
