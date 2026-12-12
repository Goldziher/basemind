//! `docs_search` in a build without the document tier: a keyword search over the stored chunks.
//!
//! The scan's ungated lane ([`crate::scanner_docs_component`]) persists the same `.doc.msgpack`
//! blobs the gated lane does, and the view's document map names them. With no vector store and no
//! embedding model in this build, the only lane available is lexical, so this ranks every live
//! document's chunks by how many query terms they carry and answers in the same shape the LanceDB
//! engine does: same page, same citation fields, same filters. The response says plainly that the
//! ranking is keyword-only and that semantic ranking needs the document tier or an installed
//! `documents` component — an empty or subtly different answer would read as "no such documents".
//!
//! The token budget, the page depth and the cursor bind to the ranking exactly as the gated lane's
//! do ([`crate::engine::ranked`]), so a client pages the same way whichever lane answered.

use ahash::AHashMap;

use crate::docs_mime::{MIME_GROUPS, mime_group};
use crate::docs_types::{
    DocChunkRef, DocCite, DocContext, DocHit, DocLaneUnavailable, DocsPage, LaneRanks, RerankReport,
};
use crate::engine::budget::budget;
use crate::engine::error::EngineError;
use crate::engine::ranked::{RANKED_FETCH, RANKED_LIMIT_DEFAULT, page_ranked, ranked_offset};
use crate::engine::timing::elapsed_us;
use crate::engine::types::search::{DocsSearchParams, DocsSearchResponse};
use crate::engine::workspace::Workspace;
use crate::extract::doc_record::{DocChunk, FileMapDoc};
use crate::path_filter::PathFilter;

/// Why the answer is keyword-only: the reason the vector lane did not run, stated once.
const VECTOR_UNAVAILABLE: &str =
    "semantic ranking needs the `documents` Cargo feature in this binary or a `documents` component";
/// The page's notice: the ranking is lexical, and what it would take to fuse a semantic one.
const KEYWORD_NOTICE: &str = "documents were ranked by keyword only: semantic ranking needs the `documents` Cargo \
                              feature in this binary or an installed `documents` component";
/// Hits one document contributes before the others rank ahead of its rest, when the caller names no
/// `per_doc` (the gated lane's default).
const PER_DOC_DEFAULT: u32 = 2;

/// The filters a request names, as this lane applies them.
struct Request {
    terms: Vec<String>,
    mime_type: Option<String>,
    mime_group: Option<String>,
    entity: Option<String>,
    keywords: Vec<String>,
    path: Option<PathFilter>,
}

impl Request {
    /// Check every argument, naming what to fix. The refusals mirror the gated lane's: an unknown
    /// `format`, an unparsable `path`, an empty `query`.
    fn parse(p: &DocsSearchParams) -> Result<Self, EngineError> {
        if p.query.trim().is_empty() {
            return Err(EngineError::invalid_argument("`docs_search`: `query` is empty"));
        }
        let format = p.format.as_deref().map(str::trim).map(str::to_ascii_lowercase);
        if let Some(format) = &format
            && !MIME_GROUPS.contains(&format.as_str())
        {
            return Err(EngineError::invalid_argument(format!(
                "`docs_search`: unknown `format` `{}`; one of {}",
                crate::quote::excerpt(format),
                MIME_GROUPS.join(", ")
            )));
        }
        let path = p
            .path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .map(PathFilter::parse)
            .transpose()
            .map_err(|reason| EngineError::invalid_argument(format!("`docs_search`: {reason}")))?;
        Ok(Self {
            terms: terms(&p.query),
            mime_type: p.mime_type.clone().filter(|mime| !mime.trim().is_empty()),
            mime_group: format,
            entity: p
                .entity
                .as_deref()
                .map(|entity| entity.trim().to_ascii_lowercase())
                .filter(|entity| !entity.is_empty()),
            keywords: split_keywords(p.keywords.as_deref()),
            path,
        })
    }

    /// Whether `doc`, at `path`, passes every metadata filter. A filter with no value passes
    /// everything, as the gated lane's predicate does.
    fn admits(&self, path: &str, doc: &FileMapDoc) -> bool {
        if self
            .path
            .as_ref()
            .is_some_and(|filter| !filter.matches(path.as_bytes()))
        {
            return false;
        }
        if self.mime_type.as_ref().is_some_and(|mime| mime != &doc.mime_type) {
            return false;
        }
        if self
            .mime_group
            .as_ref()
            .is_some_and(|group| group != mime_group(&doc.mime_type))
        {
            return false;
        }
        if !self.keywords.is_empty()
            && !doc.keywords.iter().any(|keyword| {
                let have = keyword.text.to_ascii_lowercase();
                self.keywords.iter().any(|want| &have == want)
            })
        {
            return false;
        }
        if let Some(entity) = &self.entity
            && !doc
                .entities
                .iter()
                .any(|found| found.category.to_ascii_lowercase() == *entity)
        {
            return false;
        }
        true
    }
}

/// The distinct query terms: lowercase, split on anything that is not alphanumeric.
fn terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    terms.sort_unstable();
    terms.dedup();
    terms
}

/// The `keywords` argument as its parts, lowercased.
fn split_keywords(keywords: Option<&str>) -> Vec<String> {
    keywords
        .map(|keywords| {
            keywords
                .split(',')
                .map(|keyword| keyword.trim().to_ascii_lowercase())
                .filter(|keyword| !keyword.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// One chunk that carries a query term, before its text is read.
struct Candidate {
    path: String,
    doc_key: String,
    ord: u32,
    matched: usize,
}

/// The path, content hash and extraction digest a document key names, so a ranked candidate's text
/// can be read from the blob the document map records.
type Blobs = AHashMap<String, (String, String)>;

/// The title a document records, as the page's `title`: the first non-empty `title`/`subject`.
fn title(doc: &FileMapDoc) -> Option<String> {
    doc.metadata
        .iter()
        .find(|(name, value)| {
            (name.eq_ignore_ascii_case("title") || name.eq_ignore_ascii_case("subject")) && !value.trim().is_empty()
        })
        .map(|(_, value)| value.trim().to_string())
}

/// The citation of `chunk`: its heading trail, lines and — for text sources only — the byte range.
/// A format whose chunks index rendered text rather than the file has no source byte range, exactly
/// as the gated lane reports it.
fn cite(chunk: &DocChunk, mime_type: &str) -> DocCite {
    let text_source = !matches!(mime_group(mime_type), "pdf" | "office" | "email" | "notebook");
    DocCite {
        page_start: chunk.page_start,
        page_end: chunk.page_end,
        section: (!chunk.section.is_empty()).then(|| chunk.section.clone()),
        headings: Vec::new(),
        line_start: chunk.line_start,
        line_end: chunk.line_end,
        byte_start: text_source.then_some(chunk.byte_start),
        byte_end: text_source.then_some(chunk.byte_end),
    }
}

/// The hit's text: its chunk, with the chunks on either side when the caller asked for context.
fn hit_text(chunks: &[DocChunk], ord: u32, context: bool) -> (String, DocContext) {
    let chunk = chunks.get(ord as usize);
    let Some(chunk) = chunk else {
        return (String::new(), DocContext::default());
    };
    if !context {
        return (chunk.text.clone(), DocContext::default());
    }
    let before = usize::from(ord > 0);
    let last = chunks.len().saturating_sub(1);
    let after = usize::from((ord as usize) < last);
    let first = (ord as usize).saturating_sub(before);
    let mut text = String::new();
    for neighbour in &chunks[first..=(ord as usize + after).min(last)] {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&neighbour.text);
    }
    (
        text,
        DocContext {
            before: u32::try_from(before).unwrap_or(0),
            after: u32::try_from(after).unwrap_or(0),
        },
    )
}

/// `docs_search` without the document tier. Never a "feature missing" error: an empty index answers
/// an empty page with the keyword-only notice, and a query the stored chunks answer returns its hits.
pub(crate) fn search(
    workspace: &Workspace,
    p: DocsSearchParams,
    cancelled: &dyn Fn() -> bool,
) -> Result<DocsSearchResponse, EngineError> {
    let started = std::time::Instant::now();
    let request = Request::parse(&p)?;
    if cancelled() {
        return Err(EngineError::Cancelled);
    }
    let store = workspace.store_read();
    let generation = workspace.index_generation.load(std::sync::atomic::Ordering::Relaxed);
    // A filter whose extractor is off can only come back empty; the gated lane refuses it, and this
    // one must answer the same, or an empty page would read as "no such documents" (ADR-0064).
    let refusal = crate::docs_filter::extractor_filter_refusal(
        &workspace.config.documents,
        p.entity.as_deref(),
        p.keywords
            .as_deref()
            .is_some_and(|keywords| !keywords.trim().is_empty()),
    );
    let offset = ranked_offset("docs_search", p.cursor.as_ref(), generation)?;
    let limit = p.limit.unwrap_or(RANKED_LIMIT_DEFAULT);
    let per_doc = p.per_doc.unwrap_or(PER_DOC_DEFAULT);

    // The document key each entry stores its blob under, and every live path holding that content:
    // a hit cites the first and names the rest, as the gated lane does.
    let mut blobs: Blobs = AHashMap::new();
    let mut holders: AHashMap<String, Vec<String>> = AHashMap::new();
    for (path, entry) in &store.index.doc_files {
        let doc_key = crate::store_group_live::doc_key(&entry.hash_hex, &entry.config_digest);
        holders
            .entry(entry.hash_hex.clone())
            .or_default()
            .push(path.to_str_lossy().into_owned());
        blobs.insert(doc_key, (entry.hash_hex.clone(), entry.config_digest.clone()));
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for (path, entry) in &store.index.doc_files {
        if cancelled() {
            return Err(EngineError::Cancelled);
        }
        let path = path.to_str_lossy();
        let Ok(Some(doc)) = store.read_doc_blob_by_hex(&entry.hash_hex, |doc: &FileMapDoc| doc.schema_ver) else {
            continue;
        };
        // A content-addressed blob can be rewritten by another workspace under other chunk settings:
        // the digest the entry records must be the blob's.
        if doc.config_digest != entry.config_digest || !request.admits(&path, &doc) {
            continue;
        }
        let doc_key = crate::store_group_live::doc_key(&entry.hash_hex, &entry.config_digest);
        let mut admitted = 0u32;
        for (ord, chunk) in doc.chunks.iter().enumerate() {
            let haystack = chunk.text.to_ascii_lowercase();
            let matched = request
                .terms
                .iter()
                .filter(|term| haystack.contains(term.as_str()))
                .count();
            if matched == 0 {
                continue;
            }
            if per_doc > 0 && admitted >= per_doc {
                break;
            }
            admitted += 1;
            candidates.push(Candidate {
                path: path.to_string(),
                doc_key: doc_key.clone(),
                ord: u32::try_from(ord).unwrap_or(u32::MAX),
                matched,
            });
        }
    }
    candidates.sort_by(|a, b| {
        b.matched
            .cmp(&a.matched)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.ord.cmp(&b.ord))
    });
    candidates.truncate(RANKED_FETCH as usize);

    let mut hits = Vec::with_capacity(candidates.len());
    for (rank, candidate) in candidates.iter().enumerate() {
        let Some((hash, digest)) = blobs.get(&candidate.doc_key) else {
            continue;
        };
        let Ok(Some(doc)) = store.read_doc_blob_by_hex(hash, |doc: &FileMapDoc| doc.schema_ver) else {
            continue;
        };
        if &doc.config_digest != digest {
            continue;
        }
        let Some(chunk) = doc.chunks.get(candidate.ord as usize) else {
            continue;
        };
        let (text, context) = hit_text(&doc.chunks, candidate.ord, p.context.unwrap_or(false));
        let also_at = holders
            .get(hash)
            .map(|paths| paths.iter().filter(|path| **path != candidate.path).cloned().collect())
            .unwrap_or_default();
        hits.push(DocHit {
            path: candidate.path.clone(),
            also_at,
            mime_type: doc.mime_type.clone(),
            title: title(&doc),
            package: None,
            package_version: None,
            chunk: DocChunkRef {
                doc: candidate.doc_key.clone(),
                ord: candidate.ord,
                ord_end: candidate.ord,
                of: Some(u32::try_from(doc.chunks.len()).unwrap_or(u32::MAX)),
            },
            cite: cite(chunk, &doc.mime_type),
            text,
            context,
            score: candidate.matched as f32 / request.terms.len().max(1) as f32,
            lanes: LaneRanks {
                vector: None,
                lexical: Some(u32::try_from(rank + 1).unwrap_or(u32::MAX)),
            },
            rerank_score: None,
        });
    }

    let ranked = page_ranked(
        hits,
        offset,
        limit,
        budget(p.max_tokens),
        generation,
        false,
        &crate::engine::tokens::BytesPerFour,
    );
    if let Some(reason) = refusal.filter(|_| ranked.hits.is_empty()) {
        return Err(EngineError::invalid_argument(format!("`docs_search`: {reason}")));
    }
    let next_cursor = ranked.next_cursor;
    let mut page = DocsPage {
        // The echoed query is bounded, as the gated lane's ranking bounds it: a pasted megabyte
        // must not come back in the answer.
        query: crate::quote::excerpt(&p.query),
        hits: ranked.hits,
        lanes_ran: vec!["lexical".to_string()],
        lanes_unavailable: vec![DocLaneUnavailable {
            lane: "vector".to_string(),
            reason: VECTOR_UNAVAILABLE.to_string(),
        }],
        lexical_fuzzy: false,
        vector_mode: None,
        rerank: RerankReport::default(),
        notice: Some(KEYWORD_NOTICE.to_string()),
        truncated: ranked.depth_cut,
        truncated_reason: ranked.depth_cut.then(|| "depth".to_string()),
        budgeted: ranked.budgeted,
        next_offset: next_cursor
            .as_ref()
            .and_then(|cursor| cursor.decode_in_memory().ok())
            .map(|(next, _)| u32::try_from(next).unwrap_or(u32::MAX)),
    };
    // One notice per answer: the lifecycle one wins, as on every verb tool.
    let notice = workspace.lifecycle_notice();
    if notice.is_some() {
        page.notice = None;
    }
    Ok(DocsSearchResponse {
        page,
        next_cursor,
        elapsed_us: elapsed_us(started),
        notice,
    })
}

#[cfg(test)]
#[path = "docs_search_keyword_tests.rs"]
mod tests;
