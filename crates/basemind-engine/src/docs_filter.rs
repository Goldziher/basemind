//! The `keywords` and `entity` filter rules of `docs_search`, in every build (ADR-0064).
//!
//! Both filters read what an ingest-time extractor stored, and each extractor is off by default:
//! with it off no document carries keywords or entities, and an empty result would present that as
//! "no such documents". The rule is therefore a refusal naming the setting, and the two document
//! lanes must apply it alike: the LanceDB ranking and the ungated keyword lane answer the same
//! query shape, so one build cannot turn a filter that can never match into an empty page where
//! the other refuses. The module is ungated for that reason; the `entity_filter_unavailable` check
//! stays with the tier, because a `documents` component can run named-entity recognition in a build
//! that compiles no NER backend.

use crate::config::DocumentsConfig;

/// Entity categories the ONNX backend emits besides `[documents.ner] custom_labels`.
pub const BUILTIN_ENTITY_CATEGORIES: [&str; 10] = [
    "person",
    "organization",
    "location",
    "date",
    "time",
    "money",
    "percent",
    "email",
    "phone",
    "url",
];

/// Why a `docs_search` `keywords` or `entity` filter can only come back empty under `cfg`, or
/// `None` when it can match. Both read what an ingest-time extractor stored, and each is off by
/// default: with it off no document carries keywords or entities, which an empty result would
/// present as "no such documents". An entity category the extractor never emits is refused with
/// the accepted ones.
pub fn extractor_filter_refusal(cfg: &DocumentsConfig, entity: Option<&str>, keywords: bool) -> Option<String> {
    if keywords && !cfg.keywords.enabled {
        return Some(
            "the `keywords` filter of `docs_search` matches keywords extracted at scan time, and extraction is off, \
             so no document carries any. Set `[documents.keywords] enabled = true` in basemind.toml, rescan, or \
             drop the filter."
                .to_string(),
        );
    }
    let entity = entity.map(str::trim).filter(|entity| !entity.is_empty())?;
    if !cfg.ner.enabled {
        return Some(
            "the `entity` filter of `docs_search` matches entities extracted at scan time, and extraction is off, \
             so no document carries any. Set `[documents.ner] enabled = true` in basemind.toml, rescan, or drop \
             the filter."
                .to_string(),
        );
    }
    let accepted: Vec<&str> = BUILTIN_ENTITY_CATEGORIES
        .iter()
        .copied()
        .chain(cfg.ner.custom_labels.iter().map(String::as_str))
        .collect();
    (!accepted.iter().any(|known| known.eq_ignore_ascii_case(entity))).then(|| {
        format!(
            "unknown `entity` `{}`: no document can carry it. Accepted categories: {}.",
            crate::quote::excerpt(entity),
            accepted.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extractor_filters_are_refused_when_their_extractor_is_off() {
        let mut cfg = DocumentsConfig::default();
        let keywords = extractor_filter_refusal(&cfg, None, true).expect("refused");
        assert!(keywords.contains("[documents.keywords] enabled = true"), "{keywords}");
        let entity = extractor_filter_refusal(&cfg, Some("PERSON"), false).expect("refused");
        assert!(entity.contains("[documents.ner] enabled = true"), "{entity}");
        assert_eq!(extractor_filter_refusal(&cfg, None, false), None);

        cfg.keywords.enabled = true;
        cfg.ner.enabled = true;
        cfg.ner.custom_labels = vec!["Vessel".to_string()];
        assert_eq!(extractor_filter_refusal(&cfg, Some("PERSON"), true), None);
        assert_eq!(extractor_filter_refusal(&cfg, Some("vessel"), false), None);
        let unknown = extractor_filter_refusal(&cfg, Some("planet"), false).expect("refused");
        assert!(unknown.contains("`planet`") && unknown.contains("person") && unknown.contains("Vessel"));
    }
}
