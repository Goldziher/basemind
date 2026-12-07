//! The rows one document becomes, split from the document store so the store module stays within
//! the module line cap.

use super::*;

/// The rows of one document: its document row and one row per chunk. A chunk carries its vector when
/// `with_vectors` and the vector is whole. A document over `[documents] max_chunks_per_document` keeps
/// every chunk row: the cap bounds embedding, not search, so the lexical lane still finds it.
pub(crate) fn build_doc_rows(doc: FileMapDoc, key: String, with_vectors: bool) -> DocRows {
    let title = doc
        .metadata
        .iter()
        .find(|(name, value)| {
            (name.eq_ignore_ascii_case("title") || name.eq_ignore_ascii_case("subject")) && !value.trim().is_empty()
        })
        .map(|(_, value)| value.trim().to_string());
    let mut keywords: Vec<String> = doc.keywords.iter().map(|k| k.text.trim().to_lowercase()).collect();
    keywords.sort_unstable();
    keywords.dedup();
    let dim = usize::from(doc.embedding_dim);
    let entities = &doc.entities;
    let chunks = doc
        .chunks
        .into_iter()
        .enumerate()
        .map(|(ord, chunk)| {
            let mut entity_cats: Vec<String> = entities
                .iter()
                .filter(|e| e.start < chunk.byte_end && e.end > chunk.byte_start)
                .map(|e| e.category.to_lowercase())
                .collect();
            entity_cats.sort_unstable();
            entity_cats.dedup();
            let embedding = (with_vectors && dim > 0 && chunk.embedding.len() == dim).then_some(chunk.embedding);
            DocChunkRow {
                chunk_ord: u32::try_from(ord).unwrap_or(u32::MAX),
                chunk_kind: if chunk.kind.is_empty() {
                    "unknown".to_string()
                } else {
                    chunk.kind
                },
                page_start: chunk.page_start,
                page_end: chunk.page_end,
                section: (!chunk.section.is_empty()).then(|| chunk.section.join(SECTION_SEPARATOR)),
                line_start: chunk.line_start,
                line_end: chunk.line_end,
                byte_start: chunk.byte_start,
                byte_end: chunk.byte_end,
                entity_cats,
                text: chunk.text,
                embedding,
            }
        })
        .collect();
    DocRows {
        doc_key: key,
        mime_group: mime_group(&doc.mime_type).to_string(),
        mime_type: doc.mime_type,
        title,
        keywords,
        chunks,
        package: None,
        package_version: None,
    }
}
