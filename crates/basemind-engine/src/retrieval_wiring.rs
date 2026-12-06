//! Binds the scan's retrieval seams (`crate::scan_retrieval`) to the implementations this build
//! compiles in. It belongs to the engine layer (ADR-0023): the engine is what chooses whether an
//! embedding application gets the document and vector stack. Every scan entry point takes the
//! binding as an argument, and the engine and the binaries pass [`Retrieval::local`](crate::scan_retrieval::Retrieval::local), so no core
//! module reaches the retrieval layer to pick an implementation.

use crate::scan_retrieval::Retrieval;

impl Retrieval {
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
