//! `docs_search`: hybrid search over indexed documents (ADR-0029), over the document search engine
//! (`crate::lance::docs_rank`, `crate::lance::docs_page`). This gathers what that engine works over
//! from the workspace (the view's document map, the store, the query embedder, the reranker
//! setting), keeps the ranking for the pages that follow and names the tool in its errors.
//!
//! Advertised in every build: one without the `documents` feature ranks the stored chunks by keyword
//! (`super::docs_search_keyword`), so it answers the same query shape with a notice saying the
//! ranking is lexical (ADR-0064).

#[cfg(not(all(feature = "documents", feature = "intelligence")))]
impl crate::engine::workspace::Workspace {
    /// `docs_search` in a build without the document tier: a keyword ranking over the `.doc.msgpack`
    /// blobs the ungated component lane stored.
    pub fn docs_search(
        &self,
        p: crate::engine::types::search::DocsSearchParams,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<crate::engine::types::search::DocsSearchResponse, crate::engine::error::EngineError> {
        super::docs_search_keyword::search(self, p, cancelled)
    }
}

#[cfg(all(feature = "documents", feature = "intelligence"))]
mod enabled {
    use std::sync::atomic::Ordering;

    use crate::engine::budget::budget;
    use crate::engine::cursor::Cursor;
    use crate::engine::error::EngineError;
    use crate::engine::ranked::{RANKED_LIMIT_DEFAULT, ranked_offset, ranked_retrieval};
    use crate::engine::timing::elapsed_us;
    use crate::engine::types::search::{DocsSearchParams, DocsSearchResponse};
    use crate::engine::workspace::Workspace;
    use crate::extract::doc::{DocBlobs, FileMapDoc};
    use crate::lance::docs::DocStore;
    use crate::lance::docs_rank::{DocsRequest, DocsSearchError, Filters, LiveDocs, RankInputs, RerankSettings};
    use crate::lance::docs_schema::{DocChunkHit, DocMeta};
    use crate::lance::docs_types::DocsRanking;
    use crate::scan_retrieval::RetrievalError;

    fn tool_error(error: DocsSearchError) -> EngineError {
        let message = format!("`docs_search`: {error}");
        match error {
            DocsSearchError::InvalidArgument(_) => EngineError::InvalidArgument(message),
            DocsSearchError::Unsupported(_) | DocsSearchError::NoLane(_) => EngineError::Unavailable(message),
            DocsSearchError::Store(_) => EngineError::Internal(message),
            DocsSearchError::Cancelled => EngineError::Cancelled,
        }
    }

    /// Why the vector lane is off when the embedder will not load: the load failure's own reason,
    /// without the `model unavailable:` prefix its `Display` adds. The lane wraps this in
    /// [`RetrievalError::ModelUnavailable`], and naming the failure twice would read as two of them.
    fn embedder_off(error: RetrievalError) -> String {
        let reason = match error {
            RetrievalError::ModelUnavailable(reason) => reason,
            other => other.to_string(),
        };
        format!("the embedding model could not load: {reason}")
    }

    /// The title `build_doc_rows` records: the first non-empty `title` or `subject` metadata value.
    fn doc_title(doc: &FileMapDoc) -> Option<String> {
        doc.metadata
            .iter()
            .find(|(name, value)| {
                (name.eq_ignore_ascii_case("title") || name.eq_ignore_ascii_case("subject")) && !value.trim().is_empty()
            })
            .map(|(_, value)| value.trim().to_string())
    }

    /// One chunk of `doc` as a ranking hit, the same shape the local store's chunks take.
    fn chunk_hit(doc_key: &str, doc: &FileMapDoc, ord: u32) -> Option<DocChunkHit> {
        let chunk = doc.chunks.get(usize::try_from(ord).ok()?)?;
        Some(DocChunkHit {
            doc_key: doc_key.to_string(),
            chunk_ord: ord,
            mime_type: doc.mime_type.clone(),
            chunk_kind: chunk.kind.clone(),
            page_start: chunk.page_start,
            page_end: chunk.page_end,
            section: (!chunk.section.is_empty())
                .then(|| chunk.section.join(crate::lance::docs_schema::SECTION_SEPARATOR)),
            line_start: chunk.line_start,
            line_end: chunk.line_end,
            byte_start: chunk.byte_start,
            byte_end: chunk.byte_end,
            text: chunk.text.clone(),
        })
    }

    /// The page's titles and neighbour chunks, read from the `.doc.msgpack` blobs whose keys the
    /// host ranking already looks up: a host backend holds vectors, not text, so metadata and
    /// context come from the same blob store the scan persisted.
    struct HostPage<'a> {
        store: &'a crate::store::Store,
        blobs: ahash::AHashMap<String, (String, String)>,
        cache: std::cell::RefCell<ahash::AHashMap<String, Option<FileMapDoc>>>,
    }

    impl<'a> HostPage<'a> {
        fn new(store: &'a crate::store::Store) -> Self {
            let blobs = store
                .index
                .doc_files
                .values()
                .map(|entry| {
                    (
                        crate::lance::docs::doc_key(&entry.hash_hex, &entry.config_digest),
                        (entry.hash_hex.clone(), entry.config_digest.clone()),
                    )
                })
                .collect();
            Self {
                store,
                blobs,
                cache: std::cell::RefCell::new(ahash::AHashMap::new()),
            }
        }

        fn doc(&self, key: &str) -> Option<FileMapDoc> {
            if let Some(cached) = self.cache.borrow().get(key) {
                return cached.clone();
            }
            // The blob is content-addressed and shared, so another workspace may have rewritten
            // it under other chunk settings: the digest in the key must match the blob's.
            let loaded = self.blobs.get(key).and_then(|(hash, digest)| {
                self.store
                    .read_doc_by_hex(hash)
                    .ok()
                    .flatten()
                    .filter(|doc| doc.config_digest == *digest)
            });
            self.cache.borrow_mut().insert(key.to_string(), loaded.clone());
            loaded
        }
    }

    impl crate::lance::docs_page::PageDocs for HostPage<'_> {
        fn documents(&self, keys: &[String]) -> Result<Vec<DocMeta>, RetrievalError> {
            Ok(keys
                .iter()
                .filter_map(|key| {
                    let doc = self.doc(key)?;
                    Some(DocMeta {
                        doc_key: key.clone(),
                        title: doc_title(&doc),
                        n_chunks: u32::try_from(doc.chunks.len()).unwrap_or(u32::MAX),
                        // A host blob carries no local vectors by design.
                        embedded: false,
                        package: None,
                        package_version: None,
                    })
                })
                .collect())
        }

        fn chunks(&self, wanted: &[(String, Vec<u32>)]) -> Result<Vec<DocChunkHit>, RetrievalError> {
            let mut out = Vec::new();
            for (key, ords) in wanted {
                let Some(doc) = self.doc(key) else { continue };
                out.extend(ords.iter().filter_map(|ord| chunk_hit(key, &doc, *ord)));
            }
            Ok(out)
        }
    }

    /// Whether a document's keywords carry any one of `wanted` (the argument's "any one matches"),
    /// matching the local lane's `array_has_any`. No filter passes every document.
    fn keywords_match(keywords: &[crate::extract::doc::DocKeyword], wanted: &[String]) -> bool {
        wanted.is_empty()
            || keywords.iter().any(|keyword| {
                let have = keyword.text.to_lowercase();
                wanted.iter().any(|want| have == want.to_lowercase())
            })
    }

    impl Workspace {
        /// `docs_search`: the ranking of the query (computed once per index generation and kept),
        /// and the page of it the cursor points at. Stops with [`EngineError::Cancelled`] once
        /// `cancelled` says so, between the ranking's steps and before the page is read: it runs on a
        /// blocking thread that abandoning the call does not stop.
        pub fn docs_search(
            &self,
            p: DocsSearchParams,
            cancelled: &dyn Fn() -> bool,
        ) -> Result<DocsSearchResponse, EngineError> {
            let started = std::time::Instant::now();
            let generation = self.index_generation.load(Ordering::Relaxed);
            let offset = ranked_offset("docs_search", p.cursor.as_ref(), generation)?;
            let limit = p.limit.unwrap_or(RANKED_LIMIT_DEFAULT);
            let request = DocsRequest {
                query: p.query,
                mime_type: p.mime_type,
                format: p.format,
                entity: p.entity,
                keywords: p.keywords,
                path: p.path,
            };
            let ner_available =
                crate::extract::doc_tiers::ner_compiled() || self.store_read().ner_extractor().is_some();
            let filters = Filters::parse(
                &request,
                crate::extract::doc_tiers::entity_filter_unavailable_with(ner_available),
            )
            .map_err(tool_error)?;
            // Applied only to an empty answer: a scan run with CLI or environment overrides can have
            // extracted keywords and entities that the served config does not name.
            let refusal = crate::extract::doc_tiers::extractor_filter_refusal(
                &self.config.documents,
                request.entity.as_deref(),
                request.keywords.as_deref().is_some_and(|k| !k.trim().is_empty()),
            );
            let arguments = serde_json::json!({
                "query": &request.query,
                "mime_type": &filters.mime_type,
                "format": &filters.format,
                "entity": &filters.entity,
                "keywords": &filters.keywords,
                "path": &request.path,
            });
            let store = if self.uses_local_documents() {
                self.docs_store()?
            } else {
                None
            };
            let ranking = ranked_retrieval(
                &self.ranked,
                "docs_search",
                &arguments,
                generation,
                || self.rank_docs(&request, &filters, store.as_ref(), cancelled),
                crate::lance::docs_rank::is_cacheable,
            )?;
            if cancelled() {
                return Err(EngineError::Cancelled);
            }
            let paging = crate::lance::docs_page::Paging {
                offset,
                limit,
                max_tokens: budget(p.max_tokens),
                per_doc: p.per_doc.unwrap_or(crate::lance::docs_page::PER_DOC_DEFAULT),
                context: p.context.unwrap_or(false),
            };
            // A host backend holds vectors, not text: the page's titles and neighbouring chunks
            // come from the same blobs the ranking reads. A local lane reads its store directly.
            let host_store = if self.uses_local_documents() {
                None
            } else {
                Some(self.store_read())
            };
            let host_page = host_store.as_deref().map(HostPage::new);
            let page_docs: Option<&dyn crate::lance::docs_page::PageDocs> = if self.uses_local_documents() {
                store
                    .as_ref()
                    .map(|store| store as &dyn crate::lance::docs_page::PageDocs)
            } else {
                host_page
                    .as_ref()
                    .map(|page| page as &dyn crate::lance::docs_page::PageDocs)
            };
            let mut page = crate::lance::docs_page::page(page_docs, ranking, paging);
            // A host backend holds vectors, not text: with embeddings off the scan wrote no
            // document rows, so the lanes that did run had nothing to read. Say so instead of
            // letting the empty page read as "no match".
            if !self.uses_local_documents() && !self.config.documents.embed {
                page.notice = Some(match page.notice.take() {
                    Some(existing) => format!(
                        "{existing}; document embeddings are off (`[documents] embed = false`), so a host \
                         document backend wrote no document rows to search"
                    ),
                    None => "document embeddings are off (`[documents] embed = false`), so a host document \
                             backend wrote no document rows to search"
                        .to_string(),
                });
            }
            if let Some(reason) = refusal.filter(|_| page.hits.is_empty()) {
                return Err(EngineError::invalid_argument(format!("`docs_search`: {reason}")));
            }
            let next_cursor = page
                .next_offset
                .map(|next| Cursor::encode_in_memory(u64::from(next), generation));
            let notice = self.lifecycle_notice();
            if notice.is_some() {
                page.notice = None;
            } else if let Some(pending) =
                crate::embed_progress::status(&self.cache_dir(), crate::embed_progress::now_unix_ms())
            {
                page.notice = Some(match page.notice.take() {
                    Some(existing) => format!("{existing}; {}", pending.notice()),
                    None => pending.notice(),
                });
            }
            Ok(DocsSearchResponse {
                page,
                next_cursor,
                elapsed_us: elapsed_us(started),
                notice,
            })
        }

        /// The group's document store for the configured preset, or `None` when no scan has written
        /// one. Opened without the embedding model: the lexical lane needs none.
        fn docs_store(&self) -> Result<Option<DocStore>, EngineError> {
            let preset = &self.config.documents.embedding_preset;
            let dim = crate::scanner_docs::preset_dim(preset)
                .map_err(|error| EngineError::unavailable(format!("`docs_search`: {error}")))?;
            let group = self.store_read().identity.group.clone();
            DocStore::shared_existing(
                &crate::lance::docs::group_store_dir_of(&group, preset, dim),
                dim,
                preset,
            )
            .map_err(|error| {
                EngineError::unavailable(format!("`docs_search`: the document store did not open: {error:#}"))
            })
        }

        /// Rank the query over the view's live documents.
        fn rank_docs(
            &self,
            request: &DocsRequest,
            filters: &Filters,
            store: Option<&DocStore>,
            cancelled: &dyn Fn() -> bool,
        ) -> Result<DocsRanking, EngineError> {
            if !self.uses_local_documents() {
                return self.rank_docs_host(request, filters, cancelled);
            }
            let (live, owed) = {
                let index = self.store_read();
                (
                    LiveDocs::of_store(&index, filters.path.as_ref()),
                    index.pending_vectors.docs().len(),
                )
            };
            let config = &self.config;
            let embedder = if config.documents.embed {
                self.embedder().map_err(embedder_off)
            } else {
                Err("embeddings are off (`[documents] embed = false`)".to_string())
            };
            let reranker = &config.documents.reranker;
            let rerank = reranker.enabled.then(|| RerankSettings {
                reranker: self.reranker_for(&reranker.preset),
                candidates: reranker.top_k,
            });
            let embed = |text: &str| -> Result<Vec<f32>, RetrievalError> {
                match &embedder {
                    Ok(embedder) => embedder.embed_query(text),
                    Err(reason) => Err(RetrievalError::ModelUnavailable(reason.clone())),
                }
            };
            let inputs = RankInputs {
                store,
                live,
                owed,
                embed: match &embedder {
                    Ok(_) => Ok(&embed),
                    Err(reason) => Err(RetrievalError::ModelUnavailable(reason.clone())),
                },
                rerank,
            };
            crate::lance::docs_rank::rank_until(&request.query, filters, inputs, cancelled).map_err(tool_error)
        }

        /// Rank a document query on a workspace whose vectors live in a host backend: nearest
        /// document chunks through the backend, and its lexical lane when it has one. The hit key
        /// names a document and chunk ordinal; its text and citation are read from the same
        /// `.doc.msgpack` blob the scan persisted, so the answer is the local store's.
        fn rank_docs_host(
            &self,
            request: &DocsRequest,
            filters: &Filters,
            cancelled: &dyn Fn() -> bool,
        ) -> Result<DocsRanking, EngineError> {
            let backend = self.vector_backend()?;
            let ns = self.vector_namespace()?;
            let store = self.store_read();
            let live = LiveDocs::of_store(&store, filters.path.as_ref());
            // One `doc_key -> (blob hash, extraction digest)` map for the whole ranking: a hit key
            // is looked up here, never by scanning every document entry. The digest is checked
            // against the blob's, so a blob another workspace rewrote under other chunk settings
            // is not served as this key's text.
            let blobs: ahash::AHashMap<String, (String, String)> = store
                .index
                .doc_files
                .values()
                .map(|entry| {
                    (
                        crate::lance::docs::doc_key(&entry.hash_hex, &entry.config_digest),
                        (entry.hash_hex.clone(), entry.config_digest.clone()),
                    )
                })
                .collect();
            let cache: std::cell::RefCell<ahash::AHashMap<String, Option<crate::extract::doc::FileMapDoc>>> =
                std::cell::RefCell::new(ahash::AHashMap::new());
            let resolve = |doc_key: &str, ord: u32| -> Option<crate::lance::docs_schema::DocChunkHit> {
                let mut cache = cache.borrow_mut();
                let doc = cache.entry(doc_key.to_string()).or_insert_with(|| {
                    let (hash, digest) = blobs.get(doc_key)?;
                    store
                        .read_doc_by_hex(hash)
                        .ok()
                        .flatten()
                        .filter(|doc| doc.config_digest == *digest)
                });
                let doc = doc.as_ref()?;
                // The local lane's rule (`array_has_any`): a document matches when it carries any
                // one of the requested keywords. The host holds no keyword column, so the blob's
                // are checked here.
                if !keywords_match(&doc.keywords, &filters.keywords) {
                    return None;
                }
                chunk_hit(doc_key, doc, ord)
            };

            #[cfg(feature = "code-search")]
            let function = {
                let retrieval = self.retrieval();
                let spec = crate::scan_retrieval::EmbedderSpec::from_config(&self.config);
                let embedder = std::sync::Arc::clone(&retrieval.embedder);
                move |text: &str| -> Result<Vec<f32>, RetrievalError> { embedder.embed_query(&spec, text) }
            };
            #[cfg(feature = "code-search")]
            let embed: Result<crate::lance::docs_rank::QueryEmbedder<'_>, RetrievalError> =
                if self.config.documents.embed {
                    Ok(&function)
                } else {
                    Err(RetrievalError::ModelUnavailable(
                        "embeddings are off (`[documents] embed = false`)".to_string(),
                    ))
                };
            #[cfg(not(feature = "code-search"))]
            let embed: Result<crate::lance::docs_rank::QueryEmbedder<'_>, RetrievalError> =
                Err(RetrievalError::ModelUnavailable(
                    "a host document backend needs the `code-search` feature to embed a query".to_string(),
                ));

            let reranker = &self.config.documents.reranker;
            let rerank = reranker.enabled.then(|| RerankSettings {
                reranker: self.reranker_for(&reranker.preset),
                candidates: reranker.top_k,
            });
            crate::lance::docs_rank::rank_backend(
                &request.query,
                filters,
                live,
                backend.as_ref(),
                &ns,
                embed,
                resolve,
                rerank,
                cancelled,
            )
            .map_err(tool_error)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The argument says "any one matches", as the local lane's `array_has_any` does: a
        /// document carrying one requested keyword passes a two-keyword filter.
        #[test]
        fn a_host_document_matches_any_one_requested_keyword() {
            use crate::extract::doc::DocKeyword;

            let keyword = |text: &str| DocKeyword {
                text: text.to_string(),
                score: 1.0,
                algorithm: "yake".to_string(),
            };
            let document = [keyword("Alpha")];
            assert!(keywords_match(&document, &[]), "no filter passes every document");
            assert!(keywords_match(&document, &["alpha".to_string()]));
            assert!(
                keywords_match(&document, &["beta".to_string(), "ALPHA".to_string()]),
                "one match is enough"
            );
            assert!(!keywords_match(&document, &["beta".to_string()]));
        }

        /// A failed embedder load used to be wrapped whole, so the lane message repeated
        /// `model unavailable:`. The reason is built once and named once.
        #[test]
        fn a_failed_embedder_load_is_named_once() {
            let load = RetrievalError::ModelUnavailable("unknown embedding preset 'x'".to_string());
            let lane = RetrievalError::ModelUnavailable(embedder_off(load));
            assert_eq!(
                lane.to_string(),
                "model unavailable: the embedding model could not load: unknown embedding preset 'x'"
            );
        }

        /// A host backend holds vectors, not text. The page must still carry the blob's title and,
        /// with `context`, the chunks on either side of a hit.
        #[test]
        fn a_host_page_reads_titles_and_neighbours_from_the_blob() {
            use crate::extract::doc::{DocChunk, FileMapDoc};
            use crate::lance::docs_page::{PageDocs, Paging, RANKED_DEPTH};

            let tmp = tempfile::tempdir().expect("tempdir");
            let mut store = crate::store::Store::open(tmp.path(), crate::store::VIEW_WORKING).expect("open store");
            let doc = FileMapDoc {
                schema_ver: crate::extract::SCHEMA_VER,
                mime_type: "text/markdown".to_string(),
                content: "alpha beta gamma".to_string(),
                metadata: vec![("title".to_string(), "The Guide".to_string())],
                detected_languages: Vec::new(),
                chunks: ["alpha", "beta", "gamma"]
                    .iter()
                    .enumerate()
                    .map(|(at, text)| DocChunk {
                        byte_start: at as u32,
                        byte_end: at as u32 + 1,
                        text: (*text).to_string(),
                        ..DocChunk::default()
                    })
                    .collect(),
                embedding_model: String::new(),
                embedding_dim: 0,
                keywords: Vec::new(),
                entities: Vec::new(),
                summary: None,
                language_confidences: Vec::new(),
                config_digest: "digest".to_string(),
                linear_chunked: false,
                text_fallback: false,
                embed_failed: false,
                processing_warnings: Vec::new(),
            };
            let hash = crate::hashing::hash_bytes(doc.content.as_bytes());
            store.write_doc(&hash, &doc).expect("write blob");
            let hex = crate::hashing::hex(&hash);
            store.upsert_doc(
                "guide.md",
                crate::store::DocEntry {
                    hash_hex: hex.clone(),
                    embedding_preset: "balanced".to_string(),
                    size_bytes: 1,
                    mtime: 0,
                    embedded: false,
                    embed_attempted: false,
                    config_digest: "digest".to_string(),
                },
            );
            let key = crate::lance::docs::doc_key(&hex, "digest");
            let source = HostPage::new(&store);

            let metas = source.documents(std::slice::from_ref(&key)).expect("documents");
            assert_eq!(metas[0].title.as_deref(), Some("The Guide"));
            assert_eq!(metas[0].n_chunks, 3);
            let neighbours = source.chunks(&[(key.clone(), vec![0, 2])]).expect("neighbours");
            assert_eq!(
                neighbours.iter().map(|chunk| chunk.text.as_str()).collect::<Vec<_>>(),
                ["alpha", "gamma"]
            );

            let ranking = DocsRanking {
                query: "q".to_string(),
                hits: vec![crate::lance::docs_types::RankedChunk {
                    doc: key,
                    ord: 1,
                    paths: vec!["guide.md".to_string()],
                    mime_type: "text/markdown".to_string(),
                    kind: "unknown".to_string(),
                    cite: Default::default(),
                    text: "beta".to_string(),
                    score: 1.0,
                    lanes: Default::default(),
                    rerank_score: None,
                }],
                ..DocsRanking::default()
            };
            let page = crate::lance::docs_page::page(
                Some(&source),
                ranking,
                Paging {
                    offset: 0,
                    limit: RANKED_DEPTH as u32,
                    max_tokens: None,
                    per_doc: 0,
                    context: true,
                },
            );
            let hit = page.hits.first().expect("a hit");
            assert_eq!(hit.title.as_deref(), Some("The Guide"));
            assert!(hit.text.contains("alpha") && hit.text.contains("gamma"), "{}", hit.text);
            assert_eq!((hit.context.before, hit.context.after), (1, 1));
        }

        /// A documents-only build has no host document sink (host document vectors need
        /// `code-search`): installing a backend must leave document search on the local lane, or it
        /// would answer from an empty host table while the scan keeps writing Lance.
        #[cfg(not(feature = "code-search"))]
        #[test]
        fn a_documents_only_build_keeps_the_local_document_lane() {
            let retrieval = crate::scan_retrieval::Retrieval::none()
                .backend(std::sync::Arc::new(crate::vector_backend_memory::MemoryBackend::new()));
            assert!(retrieval.uses_local_documents(), "documents_search stays local");
            assert!(!retrieval.uses_local_backend(), "the host backend is still installed");
        }
    }
}
