//! The workspace's retrieval handles: the embedding model and the code-chunk vector store, each
//! loaded on the first call that needs it and kept for the workspace's life.
//!
//! Loading a model reads it from disk (or downloads it), and an open can wait out another holder of
//! the store. Both run on the calling thread, which is never a runtime worker: the adapter runs
//! every operation on a blocking thread, where the vector store's own `block_on` is allowed.

#![cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]

use std::sync::Arc;
#[cfg(any(
    feature = "memory",
    feature = "code-search",
    all(feature = "documents", feature = "intelligence")
))]
use std::sync::PoisonError;

use super::Workspace;
#[cfg(any(
    feature = "memory",
    feature = "code-search",
    all(feature = "documents", feature = "intelligence")
))]
use super::error::EngineError;
#[cfg(all(
    not(feature = "intelligence"),
    any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    )
))]
use super::workspace_embedder::ComponentEmbedder;
#[cfg(any(
    feature = "memory",
    feature = "code-search",
    all(feature = "documents", feature = "intelligence")
))]
use super::workspace_embedder::WorkspaceEmbedder;
#[cfg(any(
    feature = "memory",
    feature = "code-search",
    all(feature = "documents", feature = "intelligence")
))]
use crate::scan_retrieval::RetrievalError;

impl Workspace {
    /// The embedding engine this workspace embeds through, loaded on first use. Callers that
    /// arrive during the load wait for it; a load that fails is tried again by the next call.
    ///
    /// # Errors
    ///
    /// Why no engine could be had: a model that will not load, or a build without the in-process
    /// embedding stack and no `semantic` component installed.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) fn embedder(&self) -> Result<Arc<WorkspaceEmbedder>, RetrievalError> {
        if let Some(embedder) = self.embedder.get() {
            return Ok(Arc::clone(embedder));
        }
        let _loading = self.embedder_loading.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(embedder) = self.embedder.get() {
            return Ok(Arc::clone(embedder));
        }
        let loaded = self.load_embedder()?;
        Ok(Arc::clone(self.embedder.get_or_init(|| Arc::new(loaded))))
    }

    /// The engine compiled into the core: xberg's preset for `[documents] embedding_preset`, with
    /// the `semantic` component asked first when one is installed.
    #[cfg(all(
        feature = "intelligence",
        any(
            feature = "memory",
            feature = "code-search",
            all(feature = "documents", feature = "intelligence")
        )
    ))]
    fn load_embedder(&self) -> Result<WorkspaceEmbedder, RetrievalError> {
        let config = &self.config;
        let embedder = crate::embeddings::SharedEmbedder::load_with_provider(
            &config.documents.embedding_preset,
            config
                .resources
                .effective_embed_threads(config.documents.embed_max_threads),
            config.resources.embed_batch_size,
            config.resources.onnx_provider,
        )?;
        Ok(WorkspaceEmbedder::InCore(Arc::new(
            embedder
                .with_pools(self.pools())
                .with_component(self.store_read().embedder().cloned()),
        )))
    }

    /// The `semantic` component's engine: this build has no in-process model, so the component is the
    /// only one there is and its absence is the failure.
    #[cfg(all(
        not(feature = "intelligence"),
        any(
            feature = "memory",
            feature = "code-search",
            all(feature = "documents", feature = "intelligence")
        )
    ))]
    fn load_embedder(&self) -> Result<WorkspaceEmbedder, RetrievalError> {
        let Some(component) = self.store_read().embedder().cloned() else {
            return Err(RetrievalError::ModelUnavailable(
                "this build has no in-process embedding stack and no `semantic` component is \
                 installed; allow it under `[components]`"
                    .to_string(),
            ));
        };
        Ok(WorkspaceEmbedder::Component(ComponentEmbedder::new(
            component,
            &self.config.documents.embedding_preset,
        )?))
    }

    /// Run `reranker` in the rerank stage of `code_search` and `docs_search`, in place of xberg's
    /// configured cross-encoder; [`crate::embeddings::NoReranker`] skips the stage. The first
    /// reranker set stays: `false` when one was already set.
    #[cfg(any(feature = "documents", feature = "code-search"))]
    pub fn set_reranker(&self, reranker: Arc<dyn crate::rerank_seam::Reranker>) -> bool {
        self.reranker.set(reranker).is_ok()
    }

    /// The reranker a search runs: the host's engine-wide one, the installed component's for this
    /// workspace, or xberg's `preset` with the configured acceleration.
    #[cfg(any(feature = "code-search", all(feature = "documents", feature = "intelligence")))]
    pub(crate) fn reranker_for(&self, preset: &str) -> Arc<dyn crate::rerank_seam::Reranker> {
        self.reranker.get().map_or_else(
            || {
                crate::rerank_seam::host_reranker(&self.root, preset).unwrap_or_else(|| {
                    #[cfg(feature = "intelligence")]
                    {
                        Arc::new(crate::embeddings::XbergReranker::new(
                            preset,
                            crate::embeddings::acceleration(self.config.resources.onnx_provider),
                        )) as Arc<dyn crate::rerank_seam::Reranker>
                    }
                    #[cfg(not(feature = "intelligence"))]
                    {
                        // No in-core cross-encoder: without a host's reranker the stage is skipped
                        // and the search reports it, rather than failing the answer.
                        let _ = preset;
                        Arc::new(crate::rerank_seam::NoReranker) as Arc<dyn crate::rerank_seam::Reranker>
                    }
                })
            },
            Arc::clone,
        )
    }

    /// Embed a search query, with the preset's query prefix (see `SharedEmbedder::embed_query`).
    #[cfg(any(feature = "memory", feature = "code-search"))]
    pub(crate) fn embed_query(&self, text: &str) -> Result<Vec<f32>, EngineError> {
        self.embed_with(text, true)
    }

    /// Embed a passage to be found later (a memory note): no query prefix.
    #[cfg(feature = "memory")]
    pub(crate) fn embed_passage(&self, text: &str) -> Result<Vec<f32>, EngineError> {
        self.embed_with(text, false)
    }

    /// Embed a code-search `near` target's signature and doc as a passage, without a query prefix.
    #[cfg(feature = "code-search")]
    pub(crate) fn embed_target(&self, text: &str) -> Result<Vec<f32>, EngineError> {
        self.embed_with(text, false)
    }

    /// Embed passages (memory notes) in one call, so a host's metered model is asked once per batch
    /// rather than once per note. The local embedder takes a batch too.
    #[cfg(feature = "memory")]
    pub(crate) fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EngineError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        #[cfg(feature = "code-search")]
        if !self.uses_local_backend() {
            let retrieval = self.retrieval();
            let spec = crate::scan_retrieval::EmbedderSpec::from_config(&self.config);
            for text in texts {
                require_text(text, false)?;
            }
            return retrieval.embedder.embed_batch(&spec, texts).map_err(embed_error);
        }
        let embedder = self
            .embedder()
            .map_err(|error| EngineError::unavailable(error.to_string()))?;
        embedder.embed_batch(texts).map_err(embed_error)
    }

    /// An empty text is the caller's to fix; a model that will not load is unavailable until it
    /// can be loaded (the embedder remembers the failure for a while). Anything else is internal.
    #[cfg(any(feature = "memory", feature = "code-search"))]
    fn embed_with(&self, text: &str, query: bool) -> Result<Vec<f32>, EngineError> {
        require_text(text, query)?;
        #[cfg(feature = "code-search")]
        if !self.uses_local_backend() {
            let retrieval = self.retrieval();
            let spec = crate::scan_retrieval::EmbedderSpec::from_config(&self.config);
            // A query keeps the preset's query-side preparation: `embed_batch` alone embeds it as
            // a passage and loses the prefix the stored rows were written with.
            let embedded = if query {
                retrieval.embedder.embed_query(&spec, text).map_err(embed_error)?
            } else {
                retrieval
                    .embedder
                    .embed_batch(&spec, &[text])
                    .map_err(embed_error)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| EngineError::internal("the host embedder returned no vector".to_string()))?
            };
            return Ok(embedded);
        }
        let embedder = self
            .embedder()
            .map_err(|error| EngineError::unavailable(error.to_string()))?;
        let embedded = if query {
            embedder.embed_query(text)
        } else {
            embedder.embed(text)
        };
        embedded.map_err(embed_error)
    }

    /// Take `retrieval` as this workspace's retrieval stack: the engine calls this once at open,
    /// and a scan that finds a host-owned vector store rewrites it (ADR-0065), so the searches
    /// that follow read the store that scan wrote to.
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    pub(crate) fn set_retrieval(&self, retrieval: crate::scan_retrieval::Retrieval) {
        self.retrieval.store(Some(Arc::new(retrieval)));
    }

    /// This workspace's retrieval stack: its engine's, else this build's, kept so every call shares
    /// one stack.
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    pub(crate) fn retrieval(&self) -> crate::scan_retrieval::Retrieval {
        if let Some(retrieval) = self.retrieval.load_full() {
            return (*retrieval).clone();
        }
        // Two calls racing here install their own build of the same stack; either is the local
        // one, and the last store wins for the calls after them.
        let local = crate::scan_retrieval::Retrieval::local();
        self.retrieval.store(Some(Arc::new(local.clone())));
        local
    }

    /// The backend the workspace's retrieval stack names, when it names one: a host that supplied
    /// its own, or a scan that bound the host's store ([`Workspace::host_vector_backend`]). One
    /// lock-free load, so the searches can ask it per call.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    fn named_backend(&self) -> Option<Arc<dyn crate::vector_backend::VectorBackend>> {
        self.retrieval.load_full()?.host_backend()
    }

    /// The host factory's answer for this workspace ([`crate::vector_seam`]), asked once and kept:
    /// the scan that writes through it and every search that reads it share one handle.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    fn seam_backend(&self) -> Option<Arc<dyn crate::vector_backend::VectorBackend>> {
        self.host_vector
            .get_or_init(|| {
                crate::vector_seam::host_backend(&crate::vector_seam::VectorHostRequest {
                    root: &self.root,
                    group: &self.identity.group,
                })
            })
            .clone()
    }

    /// The host-owned vector store this workspace's scans must write through, when one answers and
    /// the retrieval stack does not already name a backend of its own: the workspace opted into the
    /// `semantic` helper's store (ADR-0065). `None` keeps this build's own store, locally written.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) fn host_vector_backend(&self) -> Option<Arc<dyn crate::vector_backend::VectorBackend>> {
        if self.named_backend().is_some() {
            // A host bundle already names its backend: nothing a scan may replace.
            return None;
        }
        self.seam_backend()
    }

    /// The vector store every search and scan write goes through: the one the retrieval stack names
    /// (a host's, or the store a scan bound), else the host factory's (an installed component,
    /// ADR-0065), else this build's LanceDB backend over the workspace's repository group. The
    /// chosen backend is kept; a retrieval stack rewritten after that wins over the kept answer,
    /// so a search never reads a store the scan no longer writes.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) fn vector_backend(&self) -> Result<Arc<dyn crate::vector_backend::VectorBackend>, EngineError> {
        if let Some(backend) = self.vector_backend.get() {
            return Ok(self.named_backend().unwrap_or_else(|| Arc::clone(backend)));
        }
        let backend = match self.named_backend() {
            Some(backend) => backend,
            // A None answer keeps this build's store, so installing a factory can never leave a
            // workspace without a backend.
            None => match self.seam_backend() {
                Some(backend) => backend,
                #[cfg(feature = "intelligence")]
                None => Arc::new(crate::lance::backend::LanceBackend::for_group(
                    self.identity.group.clone(),
                    self.config.documents.embedding_preset.clone(),
                )),
                #[cfg(not(feature = "intelligence"))]
                None => {
                    return Err(EngineError::unavailable(
                        "this build has no in-process vector store and no `semantic` component is \
                         installed; allow it under `[components]`",
                    ));
                }
            },
        } as Arc<dyn crate::vector_backend::VectorBackend>;
        Ok(Arc::clone(self.vector_backend.get_or_init(|| backend)))
    }

    /// Whether this workspace answers its searches and writes its scan rows through this build's
    /// own LanceDB stores.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) fn uses_local_backend(&self) -> bool {
        self.retrieval().uses_local_backend()
    }

    /// Whether document search reads this build's own document lane: true in a documents-only
    /// build, whose host document sink the wiring cannot install.
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    pub(crate) fn uses_local_documents(&self) -> bool {
        self.retrieval().uses_local_documents()
    }

    /// The namespace the workspace's vectors live in: its repository group, and the embedding
    /// model and dimension the configured preset produces.
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    pub(crate) fn vector_namespace(&self) -> Result<crate::vector_backend::VectorNamespace, EngineError> {
        let host = !self.uses_local_backend();
        let (model, dim) = if !host {
            let embedder = self
                .embedder()
                .map_err(|error| EngineError::unavailable(error.to_string()))?;
            (embedder.model().to_string(), embedder.dim())
        } else {
            #[cfg(feature = "code-search")]
            {
                let spec = crate::scan_retrieval::EmbedderSpec::from_config(&self.config);
                let embedder = &self.retrieval().embedder;
                let dim = embedder
                    .dim(&spec)
                    .map_err(|error| EngineError::unavailable(error.to_string()))?;
                (embedder.model_id(&spec), dim)
            }
            // Without `code-search` there is no host `Embedder`: this build's own model writes the
            // rows, and the identity is its model key, which is what `ScanEmbedder::model_id`
            // returns in a build that has the feature. A preset name alone would not round-trip.
            #[cfg(not(feature = "code-search"))]
            {
                let embedder = self
                    .embedder()
                    .map_err(|error| EngineError::unavailable(error.to_string()))?;
                (
                    crate::embed_presets::model_key(&self.config.documents.embedding_preset).into_owned(),
                    embedder.dim(),
                )
            }
        };
        Ok(crate::vector_backend::VectorNamespace {
            partition: self
                .retrieval()
                .vector_partition()
                .map(str::to_string)
                .unwrap_or_else(|| self.identity.group.as_str().to_string()),
            model: crate::vector_backend::ModelId(model),
            dim,
        })
    }
}

/// Refuse an empty text before any model is loaded: there is nothing to embed.
#[cfg(any(feature = "memory", feature = "code-search"))]
fn require_text(text: &str, query: bool) -> Result<(), EngineError> {
    if !text.trim().is_empty() {
        return Ok(());
    }
    Err(EngineError::invalid_argument(if query {
        "`query` is empty: pass the text to search for"
    } else {
        "the text to embed is empty"
    }))
}

/// The class of an embedding failure: a model that will not load is unavailable, an input it
/// refuses is the caller's to fix, and anything else is internal.
#[cfg(any(feature = "memory", feature = "code-search"))]
fn embed_error(error: crate::scan_retrieval::RetrievalError) -> EngineError {
    #[cfg(any(
        feature = "memory",
        feature = "code-search",
        all(feature = "documents", feature = "intelligence")
    ))]
    use crate::scan_retrieval::RetrievalError;
    let message = match &error {
        RetrievalError::ModelUnavailable(reason) | RetrievalError::Runtime(reason) => format!("embed: {reason}"),
        RetrievalError::ModelLoad(source) | RetrievalError::Embed(source) => format!("embed: {source}"),
        RetrievalError::InvalidInput(reason) => format!("embed: {reason}"),
        RetrievalError::Store(source) => format!("embed: vector store: {source}"),
        RetrievalError::Cancelled => return EngineError::Cancelled,
    };
    match error {
        RetrievalError::ModelUnavailable(_) => EngineError::unavailable(message),
        RetrievalError::InvalidInput(_) => EngineError::invalid_argument(message),
        _ => EngineError::internal(message),
    }
}

#[cfg(all(test, any(feature = "memory", feature = "code-search")))]
mod tests {
    use super::*;

    /// An empty `memory_search` query is the caller's to fix; a model that will not load is
    /// unavailable for now.
    #[test]
    fn embedding_failures_are_classed_by_what_the_caller_can_do() {
        assert!(matches!(require_text("  ", true), Err(EngineError::InvalidArgument(_))));
        assert!(matches!(require_text("", false), Err(EngineError::InvalidArgument(_))));
        assert!(require_text("rivers", true).is_ok());
        let refused = crate::scan_retrieval::RetrievalError::InvalidInput("the text to embed is empty".to_string());
        assert!(matches!(embed_error(refused), EngineError::InvalidArgument(_)));
        let offline = crate::scan_retrieval::RetrievalError::ModelUnavailable("not cached".to_string());
        assert!(matches!(embed_error(offline), EngineError::Unavailable(_)));
        let other = crate::scan_retrieval::RetrievalError::Store("disk full".to_string().into());
        assert!(matches!(embed_error(other), EngineError::Internal(_)));
    }
}
