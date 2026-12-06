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
        #[cfg(all(feature = "documents", feature = "code-search"))]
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
        #[cfg(all(feature = "documents", not(feature = "code-search")))]
        {
            self.documents = std::sync::Arc::new(crate::scanner_docs_lane::DocumentLane);
            self.documents_local = true;
        }
        self
    }

    /// The retrieval implementations of this build: the embedder, vector store and document lane
    /// its features compile in, or none.
    #[must_use]
    pub fn local() -> Self {
        let retrieval = Self::none();
        #[cfg(feature = "code-search")]
        let retrieval = retrieval.embedder(std::sync::Arc::new(crate::embeddings::ScanEmbedder));
        #[cfg(any(feature = "documents", feature = "code-search"))]
        let retrieval = retrieval.vectors(std::sync::Arc::new(crate::scanner_vectors::LanceVectors));
        #[cfg(feature = "documents")]
        let retrieval = retrieval.documents(std::sync::Arc::new(crate::scanner_docs_lane::DocumentLane));
        #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
        let retrieval = retrieval.mark_local();
        retrieval
    }
}

/// [`Retrieval::local`](crate::scan_retrieval::Retrieval::local), under the name the scan entry points have always been passed it by.
#[must_use]
pub fn backend() -> Retrieval {
    Retrieval::local()
}
