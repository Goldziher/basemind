//! `docs_search`: hybrid search over indexed documents (ADR-0029), over the document search engine
//! (`crate::lance::docs_rank`, `crate::lance::docs_page`). This gathers what that engine works over
//! from the workspace (the view's document map, the store, the query embedder, the reranker
//! setting), keeps the ranking for the pages that follow and names the tool in its errors.
//!
//! Advertised in every build: one without the `documents` feature answers "rebuild with
//! `--features documents`" instead of an empty result.

#[cfg(not(feature = "documents"))]
impl crate::engine::workspace::Workspace {
    /// `docs_search` in a build without the document tier.
    pub fn docs_search(
        &self,
        _p: crate::engine::types::search::DocsSearchParams,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<(), crate::engine::error::EngineError> {
        Err(crate::engine::error::EngineError::feature_missing(
            "docs_search",
            "documents",
        ))
    }
}

#[cfg(feature = "documents")]
mod enabled {
    use std::sync::atomic::Ordering;

    use crate::engine::budget::budget;
    use crate::engine::cursor::Cursor;
    use crate::engine::error::EngineError;
    use crate::engine::ranked::{RANKED_LIMIT_DEFAULT, ranked_offset, ranked_retrieval};
    use crate::engine::timing::elapsed_us;
    use crate::engine::types::search::{DocsSearchParams, DocsSearchResponse};
    use crate::engine::workspace::Workspace;
    use crate::extract::doc::DocBlobs;
    use crate::lance::docs::DocStore;
    use crate::lance::docs_rank::{DocsRequest, DocsSearchError, Filters, LiveDocs, RankInputs, RerankSettings};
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
            let filters =
                Filters::parse(&request, crate::extract::doc_tiers::entity_filter_unavailable()).map_err(tool_error)?;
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
            let store = if self.uses_local_backend() {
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
            let mut page = crate::lance::docs_page::page(store.as_ref(), ranking, paging);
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
            if !self.uses_local_backend() {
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
                self.shared_embedder().map_err(embedder_off)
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
            // One `doc_key -> blob hash` map for the whole ranking: a hit key is looked up here,
            // never by scanning every document entry.
            let blobs: ahash::AHashMap<String, String> = store
                .index
                .doc_files
                .values()
                .map(|entry| {
                    (
                        crate::lance::docs::doc_key(&entry.hash_hex, &entry.config_digest),
                        entry.hash_hex.clone(),
                    )
                })
                .collect();
            let cache: std::cell::RefCell<ahash::AHashMap<String, Option<crate::extract::doc::FileMapDoc>>> =
                std::cell::RefCell::new(ahash::AHashMap::new());
            let resolve = |doc_key: &str, ord: u32| -> Option<crate::lance::docs_schema::DocChunkHit> {
                let mut cache = cache.borrow_mut();
                let doc = cache.entry(doc_key.to_string()).or_insert_with(|| {
                    blobs
                        .get(doc_key)
                        .and_then(|hash| store.read_doc_by_hex(hash).ok().flatten())
                });
                let doc = doc.as_ref()?;
                // The local ranker keeps only documents whose extracted keywords include every
                // requested one; the host holds no keyword column, so the blob's are read here.
                if !filters.keywords.is_empty() {
                    let keywords: Vec<String> =
                        doc.keywords.iter().map(|keyword| keyword.text.to_ascii_lowercase()).collect();
                    if !filters.keywords.iter().all(|wanted| keywords.contains(wanted)) {
                        return None;
                    }
                }
                let chunk = doc.chunks.get(usize::try_from(ord).ok()?)?;
                Some(crate::lance::docs_schema::DocChunkHit {
                    doc_key: doc_key.to_string(),
                    chunk_ord: ord,
                    mime_type: doc.mime_type.clone(),
                    chunk_kind: chunk.kind.clone(),
                    page_start: chunk.page_start,
                    page_end: chunk.page_end,
                    section: (!chunk.section.is_empty()).then(|| {
                        chunk
                            .section
                            .join(crate::lance::docs_schema::SECTION_SEPARATOR)
                    }),
                    line_start: chunk.line_start,
                    line_end: chunk.line_end,
                    byte_start: chunk.byte_start,
                    byte_end: chunk.byte_end,
                    text: chunk.text.clone(),
                })
            };

            #[cfg(feature = "code-search")]
            let function = {
                let retrieval = self.retrieval();
                let spec = crate::scan_retrieval::EmbedderSpec::from_config(&self.config);
                let embedder = std::sync::Arc::clone(&retrieval.embedder);
                move |text: &str| -> Result<Vec<f32>, RetrievalError> {
                    embedder
                        .embed_batch(&spec, &[text])
                        .map(|mut vectors| vectors.pop().unwrap_or_default())
                }
            };
            #[cfg(feature = "code-search")]
            let embed: Result<crate::lance::docs_rank::QueryEmbedder<'_>, RetrievalError> = if self.config.documents.embed {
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
    }
}
