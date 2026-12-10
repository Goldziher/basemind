//! Tests for document extraction: config projection onto xberg, phase budgets, retries and the
//! conversion from xberg's output into [`FileMapDoc`](super::FileMapDoc).

use super::*;
use xberg::types::{HeadingContext, HeadingLevel};

/// Build a `DocConfig` with every enrichment post-processor turned on so a
/// profile that strips them is observable in `to_xberg`'s output.
fn doc_config_all_enrichment_on(profile: DocumentModelProfile) -> DocConfig {
    DocConfig {
        keywords: KeywordsConfig {
            enabled: true,
            ..KeywordsConfig::default()
        },
        ner: NerConfig {
            enabled: true,
            ..NerConfig::default()
        },
        summarization: SummarizationConfig {
            enabled: true,
            ..SummarizationConfig::default()
        },
        document_models: profile,
        ..DocConfig::default()
    }
}

#[test]
fn an_unreadable_document_fails_with_the_stat_error_instead_of_picking_a_chunker_blind() {
    let missing = std::env::temp_dir().join("basemind-no-such-document.md");
    let error = extract_unembedded(&missing, Some("text/markdown"), &DocConfig::default())
        .expect_err("a missing file cannot be extracted");
    let message = error.to_string();
    assert!(message.contains("cannot stat"), "{message}");
    assert!(message.contains("basemind-no-such-document.md"), "{message}");
}

#[test]
fn the_text_retry_gets_only_the_budget_the_first_attempt_left() {
    use std::time::Duration;
    let path = Path::new("a.yaml");
    let config = DocConfig::default();
    let secs = Duration::from_secs;
    assert_eq!(retry_budget(path, secs(60), secs(45), &config), Some(secs(15)));
    assert_eq!(retry_budget(path, secs(60), secs(60), &config), None);
    assert_eq!(retry_budget(path, secs(60), secs(90), &config), None);
}

#[test]
fn the_text_retry_is_refused_once_the_phase_budget_is_spent() {
    use std::time::Duration;
    let phase = Arc::new(DocPhase::with_budget(Duration::ZERO));
    let config = DocConfig {
        phase: Some(phase),
        ..DocConfig::default()
    };
    assert_eq!(
        retry_budget(
            Path::new("a.yaml"),
            Duration::from_secs(60),
            Duration::from_secs(1),
            &config
        ),
        None
    );
}

#[test]
fn to_xberg_full_profile_keeps_enrichment_and_the_compiled_tiers() {
    let cfg = doc_config_all_enrichment_on(DocumentModelProfile::Full);
    let x = cfg.to_xberg();
    assert!(x.keywords.is_some(), "Full keeps keyword extraction");
    assert_eq!(
        x.ner.is_some(),
        crate::extract::doc_tiers::ner_compiled(),
        "Full runs NER exactly when the tier is compiled in"
    );
    assert!(x.summarization.is_some(), "Full keeps summarisation");
    assert_eq!(
        x.disable_ocr,
        !crate::extract::doc_tiers::ocr_compiled(),
        "Full leaves OCR on exactly when the tier is compiled in"
    );
    assert!(x.chunking.as_ref().and_then(|c| c.embedding.as_ref()).is_none());
}

#[test]
fn to_xberg_code_only_strips_enrichment_disables_ocr_keeps_embeddings() {
    let cfg = doc_config_all_enrichment_on(DocumentModelProfile::CodeOnly);
    let x = cfg.to_xberg();
    assert!(x.keywords.is_none(), "CodeOnly forces keywords off");
    assert!(x.ner.is_none(), "CodeOnly forces NER off");
    assert!(x.summarization.is_none(), "CodeOnly forces summarisation off");
    assert!(x.disable_ocr, "CodeOnly disables OCR");
    assert!(x.chunking.as_ref().and_then(|c| c.embedding.as_ref()).is_none());
}

#[test]
fn to_xberg_none_profile_strips_everything_including_embeddings() {
    let cfg = doc_config_all_enrichment_on(DocumentModelProfile::None_);
    let x = cfg.to_xberg();
    assert!(x.keywords.is_none(), "None strips keywords");
    assert!(x.ner.is_none(), "None strips NER");
    assert!(x.summarization.is_none(), "None strips summarisation");
    assert!(x.disable_ocr, "None disables OCR");
    assert!(
        x.chunking.as_ref().and_then(|c| c.embedding.as_ref()).is_none(),
        "None skips embeddings entirely even when embed = true"
    );
}

#[test]
fn abstractive_summarization_falls_back_to_extractive() {
    let cfg = DocConfig {
        summarization: SummarizationConfig {
            enabled: true,
            strategy: crate::config::SummarizationStrategy::Abstractive,
            max_tokens: Some(64),
        },
        ..DocConfig::default()
    };
    let summarization = cfg.to_xberg().summarization.expect("summarisation stays on");
    assert_eq!(summarization.strategy, xberg::SummaryStrategy::Extractive);
    assert_eq!(summarization.max_tokens, Some(64));
    assert!(summarization.llm.is_none());
}

#[test]
fn the_llm_ner_backend_is_never_handed_to_xberg() {
    let cfg = DocConfig {
        ner: NerConfig {
            enabled: true,
            backend: NerBackend::Llm,
            ..NerConfig::default()
        },
        ..DocConfig::default()
    };
    assert!(cfg.to_xberg().ner.is_none());
}

#[test]
fn to_xberg_defers_embedding_to_basemind() {
    let cfg = DocConfig {
        embed: true,
        embed_batch_size: 8,
        ..DocConfig::default()
    };
    let x = cfg.to_xberg();
    assert!(
        x.chunking.as_ref().and_then(|c| c.embedding.as_ref()).is_none(),
        "basemind must embed the breadcrumbed retrieval view after extraction"
    );
}

#[test]
fn to_xberg_bounds_pages_timeout_and_disables_duplicate_cache() {
    let cfg = DocConfig {
        max_pages: 37,
        extraction_timeout_secs: 42,
        ..doc_config_all_enrichment_on(DocumentModelProfile::Full)
    };

    let xberg = cfg.to_xberg();
    let security = xberg.security_limits.expect("security limits configured");
    let chunking = xberg.chunking.expect("chunking configured");

    assert!(
        !xberg.use_cache,
        "basemind's content-addressed blob cache is the only extraction cache"
    );
    assert_eq!(xberg.extraction_timeout_secs, Some(42));
    assert_eq!(security.max_pages, Some(37));
    assert_eq!(chunking.chunker_type, ChunkerType::Markdown);
}

fn input<'a>(text: &str, context: Option<&'a HeadingContext>) -> text::ChunkInput<'a> {
    text::ChunkInput {
        text: text.to_string(),
        byte_start: 0,
        byte_end: text.len(),
        kind: String::new(),
        pages: Some((3, 4)),
        section: vec!["Guide".to_string()],
        heading_context: context,
    }
}

#[test]
fn dense_retrieval_text_adds_breadcrumb_without_changing_source() {
    let source = "## Setup\n\nInstall dependencies.";
    let context = HeadingContext {
        headings: vec![
            HeadingLevel {
                level: 1,
                text: "Guide".to_string(),
            },
            HeadingLevel {
                level: 2,
                text: "Setup".to_string(),
            },
        ],
    };

    let (stored, retrieval) = text::build_chunks(
        source,
        "text/markdown",
        None,
        vec![input(source, Some(&context))],
        true,
        &text::ChunkBudget::unbounded(),
    )
    .unwrap();

    assert_eq!(stored[0].text, source);
    assert_eq!((stored[0].byte_start, stored[0].byte_end), (0, 31));
    assert_eq!(stored[0].section, vec!["Guide".to_string()]);
    assert_eq!(stored[0].page_start, None, "a Markdown file has no pages");
    assert_eq!(
        retrieval,
        vec!["# Guide > ## Setup\n\nInstall dependencies.".to_string()]
    );
}

#[test]
fn paged_formats_keep_their_pages_and_embedding_off_builds_no_input() {
    let source = "Exact source span";
    let (stored, retrieval) = text::build_chunks(
        source,
        "application/pdf",
        None,
        vec![input(source, None)],
        false,
        &text::ChunkBudget::unbounded(),
    )
    .unwrap();
    assert_eq!(stored[0].text, "Exact source span");
    assert_eq!((stored[0].page_start, stored[0].page_end), (Some(3), Some(4)));
    assert!(retrieval.is_empty());
}

#[test]
fn language_confidences_are_persisted_without_xberg_types() {
    let mapped = map_language_confidences(vec![xberg::types::LanguageConfidence {
        language: "eng".to_string(),
        confidence: 0.98,
        proportion: 0.75,
        script: "Latin".to_string(),
        reliable: true,
    }]);

    assert_eq!(
        mapped,
        vec![DocLanguageConfidence {
            language: "eng".to_string(),
            confidence: 0.98,
            proportion: 0.75,
            script: "Latin".to_string(),
            reliable: true,
        }]
    );
}
