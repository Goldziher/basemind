use super::*;

fn hit(doc: &str, ord: u32) -> DocChunkHit {
    DocChunkHit {
        doc_key: doc.to_string(),
        chunk_ord: ord,
        mime_type: "text/markdown".to_string(),
        chunk_kind: "unknown".to_string(),
        page_start: None,
        page_end: None,
        section: None,
        line_start: None,
        line_end: None,
        byte_start: 0,
        byte_end: 1,
        text: String::new(),
    }
}

fn request(query: &str, format: Option<&str>, keywords: Option<&str>, path: Option<&str>) -> DocsRequest {
    DocsRequest {
        query: query.to_string(),
        format: format.map(str::to_string),
        keywords: keywords.map(str::to_string),
        path: path.map(str::to_string),
        ..DocsRequest::default()
    }
}

/// A [`crate::vector_backend::VectorBackend`] that records the filters and fetch sizes the host
/// lanes ask for, over an in-memory table.
#[cfg(feature = "code-search")]
#[derive(Default)]
struct Recording {
    inner: crate::vector_backend_memory::MemoryBackend,
    filters: std::sync::Mutex<Vec<crate::vector_backend::Filter>>,
    fetched: std::sync::Mutex<Vec<usize>>,
}

#[cfg(feature = "code-search")]
impl crate::vector_backend::VectorBackend for Recording {
    fn capabilities(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
    ) -> Result<crate::vector_backend::VectorCapabilities, crate::scan_retrieval::RetrievalError> {
        self.inner.capabilities(ns)
    }

    fn upsert(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
        collection: crate::vector_backend::Collection,
        rows: crate::vector_backend::RowBatch,
    ) -> Result<(), crate::scan_retrieval::RetrievalError> {
        self.inner.upsert(ns, collection, rows)
    }

    fn delete(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
        collection: crate::vector_backend::Collection,
        keys: &[crate::vector_backend::RowKey],
        filter: &crate::vector_backend::Filter,
    ) -> Result<(), crate::scan_retrieval::RetrievalError> {
        self.inner.delete(ns, collection, keys, filter)
    }

    fn present(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
        collection: crate::vector_backend::Collection,
        keys: &[crate::vector_backend::RowKey],
    ) -> Result<crate::vector_backend::KeySet, crate::scan_retrieval::RetrievalError> {
        self.inner.present(ns, collection, keys)
    }

    fn stamps(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
        collection: crate::vector_backend::Collection,
        keys: &[crate::vector_backend::RowKey],
    ) -> Result<ahash::AHashMap<crate::vector_backend::RowKey, i64>, crate::scan_retrieval::RetrievalError> {
        self.inner.stamps(ns, collection, keys)
    }

    fn clear(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
        collection: crate::vector_backend::Collection,
        filter: &crate::vector_backend::Filter,
    ) -> Result<(), crate::scan_retrieval::RetrievalError> {
        self.inner.clear(ns, collection, filter)
    }

    fn nearest(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
        collection: crate::vector_backend::Collection,
        query: &[f32],
        filter: &crate::vector_backend::Filter,
        k: usize,
    ) -> Result<Vec<crate::vector_backend::VectorHit>, crate::scan_retrieval::RetrievalError> {
        self.filters.lock().unwrap().push(filter.clone());
        self.fetched.lock().unwrap().push(k);
        self.inner.nearest(ns, collection, query, filter, k)
    }

    fn lexical(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
        collection: crate::vector_backend::Collection,
        text: &str,
        filter: &crate::vector_backend::Filter,
        k: usize,
        fuzzy: bool,
    ) -> Result<Vec<crate::vector_backend::VectorHit>, crate::scan_retrieval::RetrievalError> {
        self.filters.lock().unwrap().push(filter.clone());
        self.fetched.lock().unwrap().push(k);
        self.inner.lexical(ns, collection, text, filter, k, fuzzy)
    }

    fn maintain(
        &self,
        ns: &crate::vector_backend::VectorNamespace,
    ) -> Result<(), crate::scan_retrieval::RetrievalError> {
        self.inner.maintain(ns)
    }
}

#[cfg(feature = "code-search")]
fn host_ns() -> crate::vector_backend::VectorNamespace {
    crate::vector_backend::VectorNamespace {
        partition: "test".to_string(),
        model: crate::vector_backend::ModelId("m".to_string()),
        dim: 2,
    }
}

#[cfg(feature = "code-search")]
fn host_row(doc: &str, ord: u32, vector: [f32; 2]) -> crate::vector_backend::VectorRow {
    crate::vector_backend::VectorRow {
        key: crate::vector_backend::RowKey(format!("{doc}\u{1}{ord}")),
        parent: Some(doc.to_string()),
        ordinal: ord,
        vector: vector.to_vec(),
        ..crate::vector_backend::VectorRow::default()
    }
}

#[cfg(feature = "code-search")]
fn host_query() -> impl Fn(&str) -> Result<Vec<f32>, crate::scan_retrieval::RetrievalError> {
    |_text: &str| Ok(vec![1.0, 0.0])
}

/// A host backend cannot be handed an unbounded pre-filter: above [`LIVE_KEYS_PREFILTER`] allowed
/// keys the lanes post-filter instead, and no hit outside a live document is served.
#[cfg(feature = "code-search")]
#[test]
fn a_host_ranking_over_many_live_documents_posts_no_unbounded_parent_filter() {
    use crate::vector_backend::{Collection, RowBatch, VectorBackend};

    let backend = Recording::default();
    let ns = host_ns();
    let mut by_key = AHashMap::new();
    let mut rows = Vec::new();
    for at in 0..=LIVE_KEYS_PREFILTER {
        let doc = format!("live{at}");
        by_key.insert(doc.clone(), vec![format!("{doc}.md")]);
        rows.push(host_row(&doc, 0, [1.0, 0.0]));
    }
    for at in 0..5 {
        rows.push(host_row(&format!("dead{at}"), 0, [1.0, 0.0]));
    }
    backend
        .upsert(&ns, Collection::Documents, RowBatch(rows))
        .expect("seed rows");
    let filters = Filters::parse(&request("q", None, None, None), None).expect("filters");
    let embed = host_query();
    let ranking = rank_backend(
        "q",
        &filters,
        LiveDocs { by_key },
        &backend,
        &ns,
        Ok(&embed),
        |doc, ord| Some(hit(doc, ord)),
        None,
        &|| false,
    )
    .expect("ranking");
    assert!(
        backend
            .filters
            .lock()
            .unwrap()
            .iter()
            .all(|filter| filter.parents.is_none()),
        "the allowed set stayed out of the backend filter"
    );
    assert!(
        ranking.hits.iter().all(|hit| hit.doc.starts_with("live")),
        "no hit outside a live document is served"
    );
}

/// A keyword filter can only run after ranking on a host backend, so the lane over-fetches: a
/// matching document that ranks below a full page of non-matching hits is still found.
#[cfg(feature = "code-search")]
#[test]
fn a_keyword_filter_widens_past_a_full_page_of_non_matching_hits() {
    use crate::vector_backend::{Collection, RowBatch, VectorBackend};

    let backend = Recording::default();
    let ns = host_ns();
    let mut by_key = AHashMap::new();
    let mut rows = Vec::new();
    // More than one page of non-matching hits outrank the one keyword-matching document.
    for at in 0..(LANE_CANDIDATES * 2) {
        let doc = format!("other{at}");
        by_key.insert(doc.clone(), vec![format!("{doc}.md")]);
        rows.push(host_row(&doc, 0, [1.0, 0.0]));
    }
    by_key.insert("needle".to_string(), vec!["needle.md".to_string()]);
    rows.push(host_row("needle", 0, [0.0, 1.0]));
    backend
        .upsert(&ns, Collection::Documents, RowBatch(rows))
        .expect("seed rows");
    let filters = Filters::parse(&request("q", None, Some("wanted"), None), None).expect("filters");
    let embed = host_query();
    let ranking = rank_backend(
        "q",
        &filters,
        LiveDocs { by_key },
        &backend,
        &ns,
        Ok(&embed),
        |doc, ord| (doc == "needle").then(|| hit(doc, ord)),
        None,
        &|| false,
    )
    .expect("ranking");
    assert_eq!(
        ranking.hits.first().map(|hit| hit.doc.as_str()),
        Some("needle"),
        "the keyword-matching document was found beyond the first page"
    );
    assert!(
        backend.fetched.lock().unwrap().iter().any(|&k| k > LANE_CANDIDATES),
        "the lane widened past one page"
    );
}

#[test]
fn allowed_keys_in_the_predicate_need_no_projection() {
    let predicate = DocPredicate {
        keys: Some(vec!["a".to_string()]),
        ..DocPredicate::default()
    };
    let mut asked = Vec::new();
    let (hits, capped) = project(&predicate, &AHashSet::new(), &|| false, |k| {
        asked.push(k);
        Ok(vec![hit("a", 0)])
    })
    .unwrap();
    assert_eq!((hits.len(), capped, asked), (1, false, vec![LANE_CANDIDATES]));
}

/// A cancelled search fetches no further widening: the blocking thread it runs on outlives the
/// call that started it.
#[test]
fn a_cancelled_projection_stops_widening() {
    let allowed: AHashSet<String> = ["live".to_string()].into_iter().collect();
    let asked = std::cell::RefCell::new(Vec::new());
    let cancelled = || asked.borrow().len() >= 2;
    let outcome = project(&DocPredicate::default(), &allowed, &cancelled, |k| {
        asked.borrow_mut().push(k);
        Ok((0..k).map(|i| hit("dead", i as u32)).collect())
    });
    assert!(matches!(outcome, Err(LaneError::Cancelled)), "{outcome:?}");
    assert_eq!(asked.into_inner(), vec![600, 1200]);
}

#[test]
fn a_projection_widens_until_enough_live_hits_and_says_when_it_gave_up() {
    let allowed: AHashSet<String> = ["live".to_string()].into_iter().collect();
    let predicate = DocPredicate::default();
    // Ninety-nine dead rows in a hundred: every fetch is full, the live share never reaches the lane depth.
    let mut asked = Vec::new();
    let (hits, capped) = project(&predicate, &allowed, &|| false, |k| {
        asked.push(k);
        Ok((0..k)
            .map(|i| hit(if i % 100 == 0 { "live" } else { "dead" }, i as u32))
            .collect())
    })
    .unwrap();
    assert!(capped, "the cap was reached short of {LANE_CANDIDATES} live hits");
    assert_eq!(asked.first(), Some(&600));
    assert_eq!(asked.last(), Some(&LIVE_WIDEN_CAP));
    assert!(hits.iter().all(|h| h.doc_key == "live"));

    // A store that runs out of rows is not a cut.
    let (hits, capped) = project(&predicate, &allowed, &|| false, |_| {
        Ok(vec![hit("live", 0), hit("dead", 1)])
    })
    .unwrap();
    assert_eq!((hits.len(), capped), (1, false));
}

#[test]
fn filters_are_checked_before_anything_runs() {
    let unknown_format = Filters::parse(&request("q", Some("slides"), None, None), None);
    assert!(
        matches!(unknown_format, Err(DocsSearchError::InvalidArgument(text)) if text.starts_with("unknown `format` \"slides\"; one of ") && text.contains("markdown"))
    );
    let bad_glob = Filters::parse(&request("q", None, None, Some("docs/[*")), None);
    assert!(matches!(bad_glob, Err(DocsSearchError::InvalidArgument(text)) if text.contains("read as a glob")));
    let entity = DocsRequest {
        entity: Some("person".to_string()),
        ..request("q", None, None, None)
    };
    assert!(matches!(
        Filters::parse(&entity, Some("no NER".to_string())),
        Err(DocsSearchError::Unsupported(_))
    ));
    assert!(matches!(
        Filters::parse(&request(" ", None, None, None), None),
        Err(DocsSearchError::InvalidArgument(_))
    ));
    let ok = Filters::parse(
        &request("q", Some("PDF"), Some("Flood, Barrier ,"), Some("docs/**/*.pdf")),
        None,
    )
    .unwrap();
    assert_eq!(ok.format.as_deref(), Some("pdf"));
    assert_eq!(ok.keywords, vec!["flood".to_string(), "barrier".to_string()]);
    assert!(ok.path.as_ref().unwrap().matches(b"docs/a/b.pdf"));
    assert!(!ok.path.as_ref().unwrap().matches(b"other/b.pdf"));
    // Brackets without a `*` are literal: the filter is the prefix of the Next.js-style route.
    let prefix = Filters::parse(&request("q", None, None, Some("docs/[id]/")), None).unwrap();
    assert!(prefix.path.as_ref().unwrap().matches(b"docs/[id]/notes.md"));
    assert!(!prefix.path.as_ref().unwrap().matches(b"docs/i/notes.md"));
}

#[test]
fn lanes_fuse_on_chunk_identity_and_carry_their_ranks() {
    let mut live = LiveDocs::default();
    live.by_key.insert("a".to_string(), vec!["a.md".to_string()]);
    live.by_key.insert("b".to_string(), vec!["b.md".to_string()]);
    let lanes = vec![
        (LANE_VECTOR, vec![hit("a", 1), hit("b", 0)]),
        (LANE_LEXICAL, vec![hit("b", 0), hit("gone", 0)]),
    ];
    let fused = fuse(&lanes, &live);
    let order: Vec<(&str, u32)> = fused.iter().map(|h| (h.doc.as_str(), h.ord)).collect();
    assert_eq!(
        order,
        vec![("b", 0), ("a", 1)],
        "a chunk of a document no longer live is dropped"
    );
    assert_eq!(
        fused[0].lanes,
        LaneRanks {
            vector: Some(2),
            lexical: Some(1)
        }
    );
}

#[test]
fn a_degraded_ranking_is_not_kept() {
    let mut ranking = DocsRanking {
        hits: vec![RankedChunk {
            doc: "a".to_string(),
            ord: 0,
            paths: vec!["a.md".to_string()],
            mime_type: String::new(),
            kind: String::new(),
            cite: DocCite::default(),
            text: String::new(),
            score: 1.0,
            lanes: LaneRanks::default(),
            rerank_score: None,
        }],
        ..DocsRanking::default()
    };
    assert!(is_cacheable(&ranking));
    ranking.rerank = RerankReport {
        ran: false,
        candidates: None,
        reason: Some("model".to_string()),
    };
    assert!(!is_cacheable(&ranking));
}

fn ranked_chunk(doc: &str, ord: u32, text: &str) -> RankedChunk {
    RankedChunk {
        doc: doc.to_string(),
        ord,
        paths: vec![format!("{doc}.md"), format!("copy/{doc}.md")],
        mime_type: "text/markdown".to_string(),
        kind: "unknown".to_string(),
        cite: DocCite {
            page_start: None,
            page_end: None,
            section: Some(vec!["Guide".to_string(), format!("Part {ord}")]),
            line_start: Some(ord * 10 + 1),
            line_end: Some(ord * 10 + 9),
            byte_start: Some(ord * 100),
            byte_end: Some(ord * 100 + 120),
            headings: Vec::new(),
        },
        text: text.to_string(),
        score: 1.0 / f32::from(u16::try_from(ord).unwrap() + 1),
        lanes: LaneRanks::default(),
        rerank_score: None,
    }
}

fn scored(index: usize, score: f32) -> (usize, f32) {
    (index, score)
}

#[test]
fn the_reranker_reorders_its_candidates_and_drops_nothing() {
    let mut hits: Vec<RankedChunk> = (0..5).map(|i| ranked_chunk("d", i, &i.to_string())).collect();
    let answer = vec![scored(2, 0.9), scored(0, 0.5)];
    reorder(&mut hits, 3, &answer).unwrap();
    let order: Vec<u32> = hits.iter().map(|h| h.ord).collect();
    assert_eq!(order, vec![2, 0, 1, 3, 4]);
    assert_eq!(hits[0].rerank_score, Some(0.9));
    assert_eq!(hits[2].rerank_score, None);

    let mut hits: Vec<RankedChunk> = (0..3).map(|i| ranked_chunk("d", i, "x")).collect();
    let bad = vec![scored(7, 0.1)];
    assert!(reorder(&mut hits, 2, &bad).is_err());
    assert_eq!(hits.len(), 3, "a bad answer keeps every hit");
}

/// A reranker answer with an index out of range leaves the fused order exactly as it was, with no
/// hit carrying a rerank score: it put the unscored candidates before the ones already scored.
#[test]
fn a_bad_reranker_answer_keeps_the_fused_order() {
    let mut hits: Vec<RankedChunk> = (0..4).map(|i| ranked_chunk("d", i, "x")).collect();
    let bad = vec![scored(2, 0.9), scored(7, 0.1)];
    assert!(reorder(&mut hits, 3, &bad).is_err());
    let order: Vec<u32> = hits.iter().map(|h| h.ord).collect();
    assert_eq!(order, vec![0, 1, 2, 3]);
    assert!(hits.iter().all(|h| h.rerank_score.is_none()));
}

/// Ranks the documents in reverse order, the last one best.
#[derive(Debug)]
struct Reverse;

impl crate::embeddings::Reranker for Reverse {
    fn rerank(
        &self,
        _query: &str,
        docs: &[&str],
        top: usize,
        _control: &crate::embeddings::RerankControl<'_>,
    ) -> Result<Vec<(usize, f32)>, crate::scan_retrieval::RetrievalError> {
        Ok((0..docs.len().min(top))
            .rev()
            .map(|index| (index, f32::from(u8::try_from(index).unwrap())))
            .collect())
    }
}

fn ranking_of(count: u32) -> DocsRanking {
    DocsRanking {
        hits: (0..count).map(|i| ranked_chunk("d", i, "x")).collect(),
        ..DocsRanking::default()
    }
}

#[test]
fn a_host_reranker_reorders_the_docs_hits() {
    let mut ranking = ranking_of(3);
    let settings = RerankSettings {
        reranker: std::sync::Arc::new(Reverse),
        candidates: 3,
    };

    rerank(
        "query",
        &settings,
        &mut ranking,
        &crate::embeddings::RerankControl::none(),
    );

    let order: Vec<u32> = ranking.hits.iter().map(|h| h.ord).collect();
    assert_eq!(order, vec![2, 1, 0]);
    assert!(ranking.rerank.ran);
    assert_eq!(ranking.rerank.reason, None);
}

#[test]
fn no_reranker_keeps_the_fused_docs_order_and_reports_the_skip() {
    let mut ranking = ranking_of(3);
    let settings = RerankSettings {
        reranker: std::sync::Arc::new(crate::embeddings::NoReranker),
        candidates: 3,
    };

    rerank(
        "query",
        &settings,
        &mut ranking,
        &crate::embeddings::RerankControl::none(),
    );

    let order: Vec<u32> = ranking.hits.iter().map(|h| h.ord).collect();
    assert_eq!(order, vec![0, 1, 2]);
    assert!(!ranking.rerank.ran);
    assert!(ranking.rerank.reason.is_some_and(|reason| reason.contains("skipped")));
}

fn chunk_hit(mime: &str, line_start: Option<u32>) -> DocChunkHit {
    DocChunkHit {
        doc_key: "doc".to_string(),
        chunk_ord: 0,
        mime_type: mime.to_string(),
        chunk_kind: String::new(),
        page_start: None,
        page_end: None,
        section: None,
        line_start,
        line_end: line_start,
        byte_start: 10,
        byte_end: 20,
        text: String::new(),
    }
}

#[test]
fn a_cite_has_byte_offsets_only_for_a_text_source_whose_lines_were_found() {
    let cases = [
        ("text/markdown", Some(3), Some(10)),
        ("text/plain", Some(3), Some(10)),
        ("text/markdown", None, None),
        ("application/pdf", None, None),
        ("application/x-ipynb+json", Some(3), None),
    ];
    for (mime, line, expected) in cases {
        let cite = cite_of(&chunk_hit(mime, line));
        assert_eq!(cite.byte_start, expected, "{mime} {line:?}");
        assert_eq!(cite.byte_end, expected.map(|_| 20), "{mime} {line:?}");
    }
}
