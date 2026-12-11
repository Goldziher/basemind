//! Translation of xberg's extraction output types into the plain types a document blob stores.

use std::borrow::Cow;

use super::{DocEntity, DocKeyword, DocLanguageConfidence, DocSummary};

pub(super) fn map_language_confidences(input: Vec<xberg::types::LanguageConfidence>) -> Vec<DocLanguageConfidence> {
    input
        .into_iter()
        .map(|language| DocLanguageConfidence {
            language: language.language,
            confidence: language.confidence,
            proportion: language.proportion,
            script: language.script,
            reliable: language.reliable,
        })
        .collect()
}

/// xberg's keywords as the blob stores them. Shared by both extraction paths, so a document's
/// keyword rows depend on its text and not on which extractor produced it.
pub(super) fn keyword_rows(input: Vec<xberg::keywords::Keyword>) -> Vec<DocKeyword> {
    input
        .into_iter()
        .map(|keyword| DocKeyword {
            text: keyword.text,
            score: keyword.score,
            algorithm: keyword_algorithm_str(&keyword.algorithm).to_string(),
        })
        .collect()
}

/// xberg's entities as the blob stores them; see [`keyword_rows`].
pub(super) fn entity_rows(input: Vec<xberg::types::entity::Entity>) -> Vec<DocEntity> {
    input
        .into_iter()
        .map(|entity| DocEntity {
            category: entity_category_str(entity.category).into_owned(),
            text: entity.text,
            start: entity.start,
            end: entity.end,
            confidence: entity.confidence,
        })
        .collect()
}

/// xberg's summary as the blob stores it; see [`keyword_rows`].
pub(super) fn summary_row(summary: xberg::DocumentSummary) -> DocSummary {
    DocSummary {
        text: summary.text,
        strategy: summary.strategy.to_string(),
        token_count: summary.token_count,
    }
}

/// Stable lowercase tag for xberg's `KeywordAlgorithm`. We avoid `Display`
/// because the enum doesn't derive it; matching every variant keeps the
/// translation explicit and the compiler honest if xberg adds variants.
pub(super) fn keyword_algorithm_str(alg: &xberg::KeywordAlgorithm) -> &'static str {
    match alg {
        xberg::KeywordAlgorithm::Yake => "yake",
        xberg::KeywordAlgorithm::Rake => "rake",
    }
}

/// Flatten xberg's `EntityCategory` (a closed enum with a `Custom(String)`
/// tail variant) to a lowercase string. Standard variants return a `'static`
/// borrow — zero allocation. `Custom(s)` moves `s` into a `Cow::Owned` so
/// callers can call `.into_owned()` without an extra clone for the common case.
pub(super) fn entity_category_str(category: xberg::types::entity::EntityCategory) -> Cow<'static, str> {
    use xberg::types::entity::EntityCategory::*;
    match category {
        Person => Cow::Borrowed("person"),
        Organization => Cow::Borrowed("organization"),
        Location => Cow::Borrowed("location"),
        Date => Cow::Borrowed("date"),
        Time => Cow::Borrowed("time"),
        Money => Cow::Borrowed("money"),
        Percent => Cow::Borrowed("percent"),
        Email => Cow::Borrowed("email"),
        Phone => Cow::Borrowed("phone"),
        Url => Cow::Borrowed("url"),
        Custom(s) => Cow::Owned(s),
    }
}

pub(super) fn metadata_pairs(metadata: &xberg::types::Metadata) -> Vec<(String, String)> {
    match serde_json::to_value(metadata) {
        Ok(serde_json::Value::Object(map)) => map
            .into_iter()
            .filter_map(|(k, v)| {
                let value_str = match v {
                    serde_json::Value::Null => return None,
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                };
                Some((k, value_str))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Warnings a blob keeps per document: the first ones say what went wrong, the rest repeat it.
pub(super) const MAX_KEPT_WARNINGS: usize = 8;

/// xberg's per-document processing warnings as `source: message` lines, at most
/// [`MAX_KEPT_WARNINGS`]. A document carrying any was extracted only in part.
pub(super) fn warning_lines(warnings: &[xberg::types::ProcessingWarning]) -> Vec<String> {
    warnings
        .iter()
        .take(MAX_KEPT_WARNINGS)
        .map(|warning| format!("{}: {}", warning.source, warning.message))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warning(source: &'static str, message: String) -> xberg::types::ProcessingWarning {
        xberg::types::ProcessingWarning {
            source: Cow::Borrowed(source),
            message: Cow::Owned(message),
        }
    }

    #[test]
    fn warnings_become_source_prefixed_lines_capped_at_the_keep_limit() {
        let warnings: Vec<_> = (0..MAX_KEPT_WARNINGS + 5)
            .map(|i| warning("html", format!("depth limit {i}")))
            .collect();
        let lines = warning_lines(&warnings);
        assert_eq!(lines.len(), MAX_KEPT_WARNINGS);
        assert_eq!(lines[0], "html: depth limit 0");
        assert_eq!(
            lines[MAX_KEPT_WARNINGS - 1],
            format!("html: depth limit {}", MAX_KEPT_WARNINGS - 1)
        );
    }

    #[test]
    fn no_warnings_give_no_lines() {
        assert!(warning_lines(&[]).is_empty());
    }
}
