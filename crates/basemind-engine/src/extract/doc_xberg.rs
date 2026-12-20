//! The xberg extraction configuration a [`DocConfig`] describes.

use xberg::LanguageDetectionConfig;
use xberg::core::config::processing::{ChunkerType, ChunkingConfig};
use xberg::core::config::{ConcurrencyConfig, ExtractionConfig, OcrMode};
use xberg::extractors::security::SecurityLimits;

use super::doc::DocConfig;
use super::doc_tessdata::Tessdata;
use crate::config::{DocumentModelProfile, KeywordAlgorithm, NerBackend};

impl DocConfig {
    pub(super) fn to_xberg(&self) -> ExtractionConfig {
        let strip_enrichment = matches!(
            self.document_models,
            DocumentModelProfile::CodeOnly | DocumentModelProfile::None_
        );
        // Tables repeat their header in every chunk they are split over (ADR-0029 rule 10).
        let chunking = ChunkingConfig {
            max_size: self.max_characters,
            overlap: self.overlap,
            embedding: None,
            preset: self.embedding_preset.clone(),
            chunker_type: ChunkerType::Markdown,
            table_chunking: xberg::core::config::processing::TableChunkingMode::RepeatHeader,
            ..Default::default()
        };
        let language_detection = if self.language.auto_detect {
            Some(LanguageDetectionConfig {
                enabled: true,
                min_confidence: self.language.min_confidence,
                detect_multiple: self.language.detect_multiple,
            })
        } else {
            None
        };
        let keywords = if strip_enrichment { None } else { self.xberg_keywords() };
        let ner = if strip_enrichment { None } else { self.xberg_ner() };
        let summarization = if strip_enrichment {
            None
        } else {
            self.xberg_summarization()
        };
        let bounded = crate::embeddings::resolve_embed_threads(self.embed_max_threads);
        let concurrency = Some(ConcurrencyConfig {
            max_threads: Some(bounded),
            // Defer to `max_threads` for the OCR session count. ~keep
            max_concurrent_ocr: None,
        });
        let security_limits = SecurityLimits {
            max_pages: Some(self.max_pages),
            max_archive_size: self.max_archive_bytes,
            max_files_in_archive: self.max_archive_entries,
            ..SecurityLimits::default()
        };
        let ocr_off = strip_enrichment || !super::doc_tiers::ocr_compiled();
        let tessdata = if ocr_off {
            Tessdata::Unset
        } else {
            Tessdata::resolve(crate::config::engine::with(|config| config.ocr.tessdata_dir.clone()).as_deref())
        };
        let disable_ocr = ocr_off || tessdata.disables_ocr();
        // An OCR block would also switch on OCR of pictures embedded in documents, which a
        // directory choice does not ask for. ~keep
        let ocr_embedded_images = (!matches!(tessdata, Tessdata::Unset)).then_some(false);
        ExtractionConfig {
            use_cache: false,
            ocr: tessdata.into_ocr(),
            ocr_embedded_images,
            chunking: Some(chunking),
            language_detection,
            keywords,
            ner,
            summarization,
            ocr_mode: if disable_ocr { OcrMode::Disabled } else { OcrMode::Auto },
            acceleration: crate::embeddings::acceleration(self.onnx_provider),
            concurrency,
            extraction_timeout_secs: Some(self.extraction_timeout_secs),
            security_limits: Some(security_limits),
            // Markdown keeps headings, tables and fences in the content, so the splitter cuts at
            // them and PDF chunks get a section (benchmarks/retrieval/PROBES.md).
            output_format: xberg::core::config::OutputFormat::Markdown,
            ..Default::default()
        }
    }

    /// Translate the basemind-side `SummarizationConfig` into xberg's
    /// `SummarizationConfig`. Returns `None` when summarisation is gated off —
    /// xberg treats `ExtractionConfig.summarization == None` as "do not run".
    ///
    /// Always extractive (TextRank): the LLM backend is not compiled in, and a config that still
    /// says `strategy = "abstractive"` is reported once at load
    /// ([`crate::config::trust::deprecated_settings_set`]).
    fn xberg_summarization(&self) -> Option<xberg::SummarizationConfig> {
        self.summarization.enabled.then(|| xberg::SummarizationConfig {
            strategy: xberg::SummaryStrategy::Extractive,
            max_tokens: self.summarization.max_tokens,
            llm: None,
        })
    }

    /// Translate the basemind-side `KeywordsConfig` into xberg's
    /// `KeywordConfig`. Returns `None` when keyword extraction is gated off —
    /// xberg treats `ExtractionConfig.keywords == None` as "do not run".
    ///
    /// `yake_params` / `rake_params` are typed pass-through: bad JSON is logged
    /// and dropped (xberg defaults take over) instead of failing the scan.
    fn xberg_keywords(&self) -> Option<xberg::KeywordConfig> {
        if !self.keywords.enabled {
            return None;
        }
        let ngram = if self.keywords.ngram_range.len() == 2 {
            xberg::NgramRange {
                min: self.keywords.ngram_range[0],
                max: self.keywords.ngram_range[1],
            }
        } else {
            xberg::NgramRange { min: 1, max: 3 }
        };
        let mut kc = xberg::KeywordConfig {
            algorithm: match self.keywords.algorithm {
                KeywordAlgorithm::Yake => xberg::KeywordAlgorithm::Yake,
                KeywordAlgorithm::Rake => xberg::KeywordAlgorithm::Rake,
            },
            max_keywords: self.keywords.max_keywords,
            min_score: self.keywords.min_score,
            ngram_range: ngram,
            language: None,
            yake_params: None,
            rake_params: None,
            ..Default::default()
        };
        if let Some(v) = self.keywords.yake_params.as_ref() {
            match serde_json::from_value::<xberg::keywords::YakeParams>(v.clone()) {
                Ok(p) => kc.yake_params = Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "invalid yake_params; using xberg defaults")
                }
            }
        }
        if let Some(v) = self.keywords.rake_params.as_ref() {
            match serde_json::from_value::<xberg::keywords::RakeParams>(v.clone()) {
                Ok(p) => kc.rake_params = Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "invalid rake_params; using xberg defaults")
                }
            }
        }
        if self.keywords.yake_params.is_some() && self.keywords.algorithm != KeywordAlgorithm::Yake {
            tracing::warn!(
                algorithm = ?self.keywords.algorithm,
                "yake_params set but algorithm is not Yake; params ignored"
            );
        }
        if self.keywords.rake_params.is_some() && self.keywords.algorithm != KeywordAlgorithm::Rake {
            tracing::warn!(
                algorithm = ?self.keywords.algorithm,
                "rake_params set but algorithm is not Rake; params ignored"
            );
        }
        Some(kc)
    }

    /// Translate the basemind-side `NerConfig` into xberg's
    /// `core::config::NerConfig`. `None` when NER is gated off.
    ///
    /// String category names round-trip via `EntityCategory::from(String)` —
    /// unknown names land in the `Custom(_)` variant rather than failing.
    ///
    /// Also `None` when NER cannot run in this build: the `documents-ner` tier is not compiled in,
    /// or the config selects the LLM backend, which basemind never ships. Both are reported by
    /// [`super::doc_tiers::warn_unavailable_settings`] rather than left to xberg, which would skip
    /// the first silently and fail every document on the second.
    fn xberg_ner(&self) -> Option<xberg::core::config::ner::NerConfig> {
        if !self.ner.enabled || !super::doc_tiers::ner_compiled() || self.ner.backend == NerBackend::Llm {
            return None;
        }
        Some(xberg::core::config::ner::NerConfig {
            backend: xberg::core::config::ner::NerBackendKind::Onnx,
            categories: self
                .ner
                .categories
                .iter()
                .map(|s| xberg::types::entity::EntityCategory::from(s.clone()))
                .collect(),
            model: self.ner.model.clone(),
            llm: None,
            custom_labels: self.ner.custom_labels.clone(),
        })
    }
}
