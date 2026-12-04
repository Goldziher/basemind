//! The models basemind downloads on first use, listed and fetched ahead of use: embedding presets,
//! reranker presets, the o200k tokenizer and the Tesseract trained data. Each lives in the Hugging
//! Face cache (the models under [`crate::config::engine::ModelPolicy`], the tokenizer under
//! `BASEMIND_TOKENIZER_CACHE_DIR`), except the trained data, which goes to the operator's tessdata
//! directory when one is set and to xberg's tessdata cache otherwise. A prefetch on a connected
//! machine lets an air-gapped one run from a copied cache.
//!
//! What is listed and fetched follows the build: an embedding needs `intelligence`, a reranker
//! `code-search` or `documents`, the tokenizer `tokenizer`, trained data `documents-ocr`.

use serde::Serialize;

/// What kind of model an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    Embedding,
    Reranker,
    Tokenizer,
    /// Tesseract trained data, one `<lang>.traineddata` file.
    Ocr,
}

/// The OCR languages [`prefetch`] can fetch: those whose trained data xberg pins to a revision and
/// a SHA-256.
#[cfg(feature = "documents-ocr")]
const OCR_LANGUAGES: &[&str] = &["eng"];

/// A model this build can download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelEntry {
    pub kind: ModelKind,
    /// The preset name, or the Hugging Face repository for the tokenizer.
    pub name: String,
    /// The Hugging Face repository the files come from.
    pub repo: String,
    pub description: String,
}

/// Which models [`prefetch`] fetches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// Embedding preset names.
    pub embeddings: Vec<String>,
    /// Reranker preset names.
    pub rerankers: Vec<String>,
    /// Whether to fetch the o200k tokenizer.
    pub tokenizer: bool,
    /// Tesseract language codes whose trained data to fetch.
    pub ocr: Vec<String>,
}

impl Selection {
    /// Whether nothing is selected.
    pub fn is_empty(&self) -> bool {
        self.embeddings.is_empty() && self.rerankers.is_empty() && !self.tokenizer && self.ocr.is_empty()
    }

    /// The models a default configuration uses, each only when this build can fetch it.
    pub fn defaults() -> Self {
        Self {
            embeddings: if cfg!(feature = "intelligence") {
                vec![crate::config::documents::DocumentsConfig::default().embedding_preset]
            } else {
                Vec::new()
            },
            rerankers: if cfg!(any(feature = "code-search", feature = "documents")) {
                vec![crate::config::RerankerConfig::default().preset]
            } else {
                Vec::new()
            },
            tokenizer: cfg!(feature = "tokenizer"),
            ocr: if cfg!(feature = "documents-ocr") {
                vec!["eng".to_string()]
            } else {
                Vec::new()
            },
        }
    }
}

/// Why a model could not be listed or fetched.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ModelError {
    /// The name is not a preset of this build.
    #[error("unknown {kind} '{name}'; `basemind models list` shows the available ones")]
    Unknown { kind: &'static str, name: String },
    /// The build does not include the model's feature.
    #[error("this build cannot fetch {kind} models: it lacks the `{feature}` feature")]
    NotBuilt { kind: &'static str, feature: &'static str },
    /// The download or load failed.
    #[error("fetch {kind} '{name}': {reason}")]
    Fetch {
        kind: &'static str,
        name: String,
        reason: String,
    },
}

/// Every model this build can download.
pub fn list() -> Vec<ModelEntry> {
    #[allow(unused_mut, reason = "no model feature is on in a bare engine build")]
    let mut entries = Vec::new();
    #[cfg(feature = "intelligence")]
    entries.extend(xberg::embeddings::EMBEDDING_PRESETS.iter().map(|preset| ModelEntry {
        kind: ModelKind::Embedding,
        name: preset.name.clone(),
        repo: preset.model_repo.clone(),
        description: preset.description.clone(),
    }));
    #[cfg(any(feature = "code-search", feature = "documents"))]
    entries.extend(xberg::reranking::RERANKER_PRESETS.iter().map(|preset| ModelEntry {
        kind: ModelKind::Reranker,
        name: preset.name.clone(),
        repo: preset.model_repo.clone(),
        description: preset.description.clone(),
    }));
    #[cfg(feature = "tokenizer")]
    entries.push(ModelEntry {
        kind: ModelKind::Tokenizer,
        name: xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL.to_string(),
        repo: xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL.to_string(),
        description: "o200k tokenizer behind `basemind admin tokens` and document token counts".to_string(),
    });
    #[cfg(feature = "documents-ocr")]
    entries.extend(OCR_LANGUAGES.iter().map(|language| ModelEntry {
        kind: ModelKind::Ocr,
        name: (*language).to_string(),
        repo: "tesseract-ocr/tessdata_fast".to_string(),
        description: format!(
            "Tesseract {language}.traineddata, pinned to a revision and SHA-256 by xberg; written to \
             `BASEMIND_TESSDATA_DIR` when set"
        ),
    }));
    entries
}

/// Download `selection` into the Hugging Face cache, calling `progress` with each model before its
/// fetch starts, and stop at the first failure. A model already cached is verified, not downloaded
/// again. Returns the fetched models.
pub fn prefetch(selection: &Selection, mut progress: impl FnMut(&ModelEntry)) -> Result<Vec<ModelEntry>, ModelError> {
    let wanted = resolve(selection)?;
    for entry in &wanted {
        progress(entry);
        fetch(entry)?;
    }
    Ok(wanted)
}

/// `selection` as listed entries, refusing a name no preset has or a model this build lacks.
fn resolve(selection: &Selection) -> Result<Vec<ModelEntry>, ModelError> {
    let available = list();
    let find = |kind: ModelKind, label: &'static str, feature: &'static str, name: &str| {
        if !available.iter().any(|entry| entry.kind == kind) {
            return Err(ModelError::NotBuilt { kind: label, feature });
        }
        available
            .iter()
            .find(|entry| entry.kind == kind && entry.name == name)
            .cloned()
            .ok_or_else(|| ModelError::Unknown {
                kind: label,
                name: name.to_string(),
            })
    };
    let mut wanted = Vec::new();
    for name in &selection.embeddings {
        wanted.push(find(ModelKind::Embedding, "embedding", "intelligence", name)?);
    }
    for name in &selection.rerankers {
        wanted.push(find(ModelKind::Reranker, "reranker", "code-search", name)?);
    }
    if selection.tokenizer {
        let name = available
            .iter()
            .find(|entry| entry.kind == ModelKind::Tokenizer)
            .map(|entry| entry.name.clone())
            .ok_or(ModelError::NotBuilt {
                kind: "tokenizer",
                feature: "tokenizer",
            })?;
        wanted.push(find(ModelKind::Tokenizer, "tokenizer", "tokenizer", &name)?);
    }
    for name in &selection.ocr {
        wanted.push(find(ModelKind::Ocr, "OCR language", "documents-ocr", name)?);
    }
    Ok(wanted)
}

fn fetch(entry: &ModelEntry) -> Result<(), ModelError> {
    let label = match entry.kind {
        ModelKind::Embedding => "embedding",
        ModelKind::Reranker => "reranker",
        ModelKind::Tokenizer => "tokenizer",
        ModelKind::Ocr => "OCR language",
    };
    fetch_kind(entry).map_err(|reason| ModelError::Fetch {
        kind: label,
        name: entry.name.clone(),
        reason,
    })
}

#[cfg(any(
    feature = "intelligence",
    feature = "code-search",
    feature = "documents",
    feature = "tokenizer"
))]
fn fetch_kind(entry: &ModelEntry) -> Result<(), String> {
    match entry.kind {
        #[cfg(feature = "intelligence")]
        ModelKind::Embedding => xberg::embeddings::warm_model(
            &xberg::EmbeddingModelType::Preset {
                name: entry.name.clone(),
            },
            crate::config::engine::model_cache_dir(),
        )
        .map_err(|error| error.to_string()),
        #[cfg(any(feature = "code-search", feature = "documents"))]
        ModelKind::Reranker => {
            let config = xberg::core::config::RerankerConfig {
                model: xberg::core::config::RerankerModelType::Preset {
                    name: entry.name.clone(),
                },
                top_k: Some(1),
                cache_dir: crate::config::engine::model_cache_dir(),
                ..Default::default()
            };
            xberg::rerank("warm".to_string(), vec!["warm".to_string()], &config)
                .map(|_| ())
                .map_err(|error| error.to_string())
        }
        #[cfg(feature = "tokenizer")]
        ModelKind::Tokenizer => xberg::chunking::preload_tokenizer(xberg::chunking::TokenizerSource::Pretrained(
            xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL,
        ))
        .map_err(|error| error.to_string()),
        #[cfg(feature = "documents-ocr")]
        ModelKind::Ocr => {
            let dir = crate::config::engine::with(|config| config.ocr.tessdata_dir.clone());
            xberg::ocr::TessdataManager::for_model(dir, xberg::core::config::TessdataModel::Fast)
                .ensure_languages(&[entry.name.as_str()])
                .map(|_| ())
                .map_err(|error| error.to_string())
        }
        #[allow(unreachable_patterns, reason = "a kind whose feature is off has no listed entry")]
        _ => Err("not built into this binary".to_string()),
    }
}

#[cfg(not(any(
    feature = "intelligence",
    feature = "code-search",
    feature = "documents",
    feature = "tokenizer"
)))]
fn fetch_kind(_entry: &ModelEntry) -> Result<(), String> {
    Err("not built into this binary".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_selection_fetches_nothing() {
        let mut seen = 0;
        let fetched = prefetch(&Selection::default(), |_| seen += 1).expect("nothing to fail");
        assert!(fetched.is_empty());
        assert_eq!(seen, 0);
    }

    #[test]
    fn an_unknown_preset_is_refused_before_any_fetch() {
        let selection = Selection {
            embeddings: vec!["no-such-preset".to_string()],
            ..Selection::default()
        };
        let mut seen = 0;
        let error = prefetch(&selection, |_| seen += 1).expect_err("refused");
        assert_eq!(seen, 0, "no download starts for a name that is not a preset");
        assert!(
            matches!(error, ModelError::Unknown { .. } | ModelError::NotBuilt { .. }),
            "{error}"
        );
    }

    #[test]
    fn the_defaults_name_only_models_this_build_lists() {
        let defaults = Selection::defaults();
        let listed = list();
        for name in &defaults.embeddings {
            assert!(
                listed.iter().any(|e| e.kind == ModelKind::Embedding && &e.name == name),
                "{name}"
            );
        }
        for name in &defaults.rerankers {
            assert!(
                listed.iter().any(|e| e.kind == ModelKind::Reranker && &e.name == name),
                "{name}"
            );
        }
        for name in &defaults.ocr {
            assert!(
                listed.iter().any(|e| e.kind == ModelKind::Ocr && &e.name == name),
                "{name}"
            );
        }
        assert_eq!(
            defaults.tokenizer,
            listed.iter().any(|e| e.kind == ModelKind::Tokenizer)
        );
    }

    #[test]
    fn an_unpinned_ocr_language_is_refused_before_any_fetch() {
        let selection = Selection {
            ocr: vec!["no-such-language".to_string()],
            ..Selection::default()
        };
        let mut seen = 0;
        let error = prefetch(&selection, |_| seen += 1).expect_err("refused");
        assert_eq!(seen, 0, "no download starts for a language that is not pinned");
        assert!(
            matches!(error, ModelError::Unknown { .. } | ModelError::NotBuilt { .. }),
            "{error}"
        );
    }

    #[cfg(feature = "documents-ocr")]
    #[test]
    fn english_trained_data_is_listed_with_its_repository() {
        let entry = list()
            .into_iter()
            .find(|e| e.kind == ModelKind::Ocr)
            .expect("listed");
        assert_eq!(entry.name, "eng");
        assert_eq!(entry.repo, "tesseract-ocr/tessdata_fast");
    }

    #[cfg(feature = "tokenizer")]
    #[test]
    fn the_tokenizer_is_listed_by_its_repository() {
        let entry = list()
            .into_iter()
            .find(|e| e.kind == ModelKind::Tokenizer)
            .expect("listed");
        assert_eq!(entry.name, xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL);
    }
}
