//! Named-entity recognition through the `semantic` component seam (#854).
//!
//! When a host installs a NER extractor, it answers over the document's final indexed text and
//! replaces the entities the built-in extractor produced (if any). A build without `documents-ner`
//! stores entities this way; a build with the tier keeps its in-core result when no helper is
//! installed or the helper fails, so a missing component never loses the built-in answer.

use std::sync::Arc;

use super::doc_record::{DocConfig, DocEntity, FileMapDoc};
use crate::config::{DocumentModelProfile, NerBackend};
use crate::ner_seam::NerExtractor;

/// Replace `doc.entities` with the entities `ner` answers, when `config` asks for NER and `ner` is
/// installed. A helper failure logs and keeps the built-in entities.
pub(crate) fn apply_component_ner(doc: &mut FileMapDoc, config: &DocConfig, ner: Option<&Arc<dyn NerExtractor>>) {
    let Some(extractor) = ner else {
        return;
    };
    if !config.ner.enabled
        || config.ner.backend == NerBackend::Llm
        || matches!(
            config.document_models,
            DocumentModelProfile::CodeOnly | DocumentModelProfile::None_
        )
    {
        return;
    }
    if doc.content.trim().is_empty() {
        doc.entities.clear();
        return;
    }
    match extractor.extract_entities(&doc.content, &config.ner) {
        Ok(entities) => {
            doc.entities = entities
                .into_iter()
                .map(|entity| DocEntity {
                    category: entity.category,
                    text: entity.text,
                    start: entity.start,
                    end: entity.end,
                    confidence: entity.confidence,
                })
                .collect();
        }
        Err(reason) => {
            tracing::warn!(%reason, "the semantic component could not extract entities; keeping the built-in result");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::{NerBackend, NerConfig};
    use crate::extract::doc_record::{DocEntity, from_extracted};
    use crate::extract::doc_seam::{DocumentEntity, ExtractedDocument};
    use crate::ner_seam::NerEntity as SeamEntity;

    struct StubNer(Result<Vec<SeamEntity>, String>);

    impl NerExtractor for StubNer {
        fn extract_entities(&self, _text: &str, _config: &NerConfig) -> Result<Vec<SeamEntity>, String> {
            self.0.clone()
        }
    }

    fn doc_with(text: &str, existing: Vec<DocEntity>) -> FileMapDoc {
        let extracted = ExtractedDocument {
            text: text.to_string(),
            entities: vec![DocumentEntity {
                text: "old".to_string(),
                category: "person".to_string(),
                count: 1,
            }],
            ..ExtractedDocument::default()
        };
        let mut doc = from_extracted(Path::new("a.txt"), "text/plain", &enabled_config(), extracted);
        doc.entities = existing;
        doc
    }

    fn enabled_config() -> DocConfig {
        DocConfig {
            ner: NerConfig {
                enabled: true,
                backend: NerBackend::Onnx,
                ..NerConfig::default()
            },
            ..DocConfig::default()
        }
    }

    #[test]
    fn the_component_answer_replaces_the_built_in_entities_with_its_spans() {
        let extractor: Arc<dyn NerExtractor> = Arc::new(StubNer(Ok(vec![SeamEntity {
            text: "Ada".to_string(),
            category: "person".to_string(),
            start: 0,
            end: 3,
            confidence: Some(0.9),
        }])));
        let cfg = enabled_config();
        let mut doc = doc_with("Ada works at Acme", Vec::new());
        apply_component_ner(&mut doc, &cfg, Some(&extractor));
        assert_eq!(
            doc.entities,
            vec![DocEntity {
                category: "person".to_string(),
                text: "Ada".to_string(),
                start: 0,
                end: 3,
                confidence: Some(0.9),
            }]
        );
    }

    #[test]
    fn a_failed_component_keeps_the_built_in_entities() {
        let extractor: Arc<dyn NerExtractor> = Arc::new(StubNer(Err("the helper is unavailable".to_string())));
        let cfg = enabled_config();
        let existing = vec![DocEntity {
            category: "organization".to_string(),
            text: "Acme".to_string(),
            start: 12,
            end: 16,
            confidence: None,
        }];
        let mut doc = doc_with("Ada works at Acme", existing.clone());
        apply_component_ner(&mut doc, &cfg, Some(&extractor));
        assert_eq!(doc.entities, existing);
    }

    #[test]
    fn ner_off_or_an_empty_document_does_not_ask_the_component() {
        let extractor: Arc<dyn NerExtractor> = Arc::new(StubNer(Ok(vec![SeamEntity {
            text: "Ada".to_string(),
            category: "person".to_string(),
            start: 0,
            end: 3,
            confidence: None,
        }])));
        let disabled = DocConfig::default();
        let mut doc = doc_with("Ada works at Acme", Vec::new());
        apply_component_ner(&mut doc, &disabled, Some(&extractor));
        assert!(doc.entities.is_empty(), "NER is off by default");

        let mut blank = doc_with("   ", Vec::new());
        apply_component_ner(&mut blank, &enabled_config(), Some(&extractor));
        assert!(blank.entities.is_empty());
    }

    #[cfg(all(feature = "documents", feature = "intelligence"))]
    #[test]
    fn the_entity_filter_is_allowed_with_a_component_even_without_the_tier() {
        use crate::config::DocumentsConfig;
        use crate::extract::doc_tiers::entity_filter_unavailable_with;

        let cfg = DocumentsConfig {
            ner: NerConfig {
                enabled: true,
                ..NerConfig::default()
            },
            ..DocumentsConfig::default()
        };
        assert!(crate::docs_filter::extractor_filter_refusal(&cfg, Some("person"), false).is_none());
        assert!(entity_filter_unavailable_with(true).is_none());
        // Without any NER backend the refusal names the feature.
        assert!(entity_filter_unavailable_with(false).is_some());
    }
}
