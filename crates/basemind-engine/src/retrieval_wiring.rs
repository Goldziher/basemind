//! Binds the scan's retrieval seams (`crate::scan_retrieval`) to the implementations this build
//! compiles in. It belongs to the engine layer (ADR-0023): the engine is what chooses whether an
//! embedding application gets the document and vector stack. Every scan entry point takes the
//! binding as an argument, and the engine and the binaries pass [`Retrieval::local`](crate::scan_retrieval::Retrieval::local), so no core
//! module reaches the retrieval layer to pick an implementation.

use crate::scan_retrieval::Retrieval;

impl Retrieval {
    /// Run the engine's vector searches and scan writes through `backend` instead of this build's
    /// LanceDB stores. A host that supplies one keeps its vectors wherever it likes; the engine then
    /// creates no `code-lance/`, `lance/` or `memory.lance/` directory, and the scan's code and
    /// document rows are written to the backend under the same namespace the searches read. A
    /// documents-only build keeps its own document lane, which a host backend cannot replace.
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    #[must_use]
    pub fn backend(mut self, backend: std::sync::Arc<dyn crate::vector_backend::VectorBackend>) -> Self {
        self.backend = backend;
        self.local_backend = false;
        #[cfg(feature = "code-search")]
        {
            self.vectors = std::sync::Arc::new(crate::scan_retrieval::backend_vectors::BackendVectors::with_wiring(
                std::sync::Arc::clone(&self.backend),
                std::sync::Arc::clone(&self.wiring),
            ));
        }
        #[cfg(all(feature = "documents", feature = "code-search", feature = "intelligence"))]
        {
            self.documents = std::sync::Arc::new(crate::scanner_docs::BackendDocuments::with_wiring(
                std::sync::Arc::clone(&self.backend),
                std::sync::Arc::clone(&self.wiring),
            ));
            // The host document sink owns document search: host document vectors need
            // `code-search`. A documents-only build keeps the local lane below.
            self.documents_local = false;
        }
        // A documents-only build has no host document sink: its own lane keeps indexing and
        // searching documents while the host backend covers memory.
        #[cfg(all(feature = "documents", feature = "intelligence", not(feature = "code-search")))]
        {
            self.documents = std::sync::Arc::new(crate::scanner_docs_lane::DocumentLane::new());
            self.documents_local = true;
        }
        self
    }

    /// The retrieval implementations of this build: the embedder, vector store and document lane
    /// its features compile in, or none.
    #[must_use]
    pub fn local() -> Self {
        #[cfg(feature = "intelligence")]
        {
            Self::local_with_components(None)
        }
        #[cfg(not(feature = "intelligence"))]
        {
            Self::none()
        }
    }

    /// [`Retrieval::local`] whose batches are asked of `component` first, before the embedder this
    /// build compiles in (ADR-0063, #857). The engine passes the embedder its store resolved from
    /// the installed `semantic` component; a failed batch is embedded in process.
    #[cfg(feature = "intelligence")]
    #[must_use]
    pub(crate) fn local_with_components(component: Option<std::sync::Arc<dyn crate::embed_seam::Embedder>>) -> Self {
        let retrieval = Self::none();
        #[cfg(feature = "code-search")]
        let mut retrieval = retrieval.embedder(std::sync::Arc::new(crate::embeddings::ScanEmbedder::with_component(
            component.clone(),
        )));
        #[cfg(feature = "code-search")]
        {
            // This is this build's own embedder, so a scan may recompose it with the component's
            // seam; `Retrieval::embedder` clears the marker for a host's own.
            retrieval.builtin_embedder = true;
        }
        #[cfg(not(feature = "code-search"))]
        let _ = component;
        #[cfg(all(feature = "intelligence", any(feature = "documents", feature = "code-search")))]
        let retrieval = retrieval.vectors(std::sync::Arc::new(crate::scanner_vectors::LanceVectors));
        #[cfg(all(feature = "documents", feature = "intelligence"))]
        let retrieval = retrieval.documents(std::sync::Arc::new(
            crate::scanner_docs_lane::DocumentLane::with_component(component.clone()),
        ));
        #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
        let retrieval = retrieval.mark_local();
        retrieval
    }

    /// Ask `component` first for every batch this build embeds in process (ADR-0063, #857).
    ///
    /// The engine attaches the embedder its store resolved from the installed `semantic` component
    /// at the point a scan holds the store, so the scan's chunks go through the helper too. A host
    /// that supplied its own embedder keeps it: nothing a host owns is replaced.
    #[cfg(all(feature = "intelligence", feature = "code-search"))]
    #[must_use]
    pub(crate) fn asking_component(self, component: Option<std::sync::Arc<dyn crate::embed_seam::Embedder>>) -> Self {
        if component.is_none() || !self.local_backend || !self.builtin_embedder {
            return self;
        }
        self.embedder(std::sync::Arc::new(crate::embeddings::ScanEmbedder::with_component(
            component,
        )))
    }
}

/// [`Retrieval::local`](crate::scan_retrieval::Retrieval::local), under the name the scan entry points have always been passed it by.
#[must_use]
pub fn backend() -> Retrieval {
    Retrieval::local()
}

/// The retrieval a scan writer that holds no [`Workspace`](crate::engine::Workspace) runs with for
/// `root`'s repository group: [`backend`], rewritten to the store an installed component owns when
/// the host factory answers (ADR-0065).
///
/// Every writer that holds no [`Workspace`](crate::engine::Workspace) passes through this — the
/// daemon's pool, the CLI scan and rescan, the watcher and the embedding worker — so a pass any of
/// them runs lands in the same store the searches read rather than in this build's LanceDB store.
#[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
#[must_use]
pub fn backend_for(root: &std::path::Path, group: &crate::workspace_id::GroupId) -> Retrieval {
    let retrieval = backend();
    match crate::vector_seam::host_backend(&crate::vector_seam::VectorHostRequest { root, group }) {
        Some(host) => retrieval.backend(host),
        None => retrieval,
    }
}
