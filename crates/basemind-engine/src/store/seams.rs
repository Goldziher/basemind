//! The store's component seams: the document extractor and the embedder an installed component
//! backs (ADR-0063, #855, #857).
//!
//! Split out of `store.rs` at the module-size cap. Both follow one shape: the host's process-global
//! factory answers for the workspace root at [`Store::open`], the store keeps the answer, and the
//! tier that needs it asks the store before the engine compiled into the core.

use super::Store;

impl Store {
    /// The document extractor an installed component backs, if the host set one.
    ///
    /// The document pass asks it before the extractor compiled into the core: a `Declined` answer or
    /// no extractor at all runs the built-in extractor, and a failure falls back to it for that one
    /// document (ADR-0063, #855).
    #[must_use]
    pub fn document_extractor(&self) -> Option<&std::sync::Arc<dyn crate::extract::doc_seam::DocumentExtractor>> {
        self.document_extractor.as_ref()
    }

    /// Install `extractor` as the document pass's first extractor, replacing any earlier one.
    ///
    /// Set once per store, when the host opens the workspace and knows which components are
    /// installed; the production wiring is [`Store::open`]'s host lookup.
    #[must_use]
    pub fn with_document_extractor(
        mut self,
        extractor: std::sync::Arc<dyn crate::extract::doc_seam::DocumentExtractor>,
    ) -> Self {
        self.document_extractor = Some(extractor);
        self
    }

    /// The embedder an installed `semantic` component backs, if the host set one.
    ///
    /// The retrieval tier asks it before the embedder compiled into the core: no embedder at all, a
    /// failure, or an answer of the wrong shape embeds that batch in process (ADR-0063, #857).
    #[must_use]
    pub fn embedder(&self) -> Option<&std::sync::Arc<dyn crate::embed_seam::Embedder>> {
        self.embedder.as_ref()
    }

    /// Install `embedder` as the retrieval tier's first embedder, replacing any earlier one.
    ///
    /// Set once per store, when the host opens the workspace and knows which components are
    /// installed; the production wiring is [`Store::open`]'s host lookup.
    #[must_use]
    pub fn with_embedder(mut self, embedder: std::sync::Arc<dyn crate::embed_seam::Embedder>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    /// The named-entity extractor an installed `semantic` component backs, if the host set one.
    #[must_use]
    pub fn ner_extractor(&self) -> Option<&std::sync::Arc<dyn crate::ner_seam::NerExtractor>> {
        self.ner_extractor.as_ref()
    }

    /// Install `extractor` as the document pass's named-entity extractor for tests.
    #[must_use]
    pub fn with_ner_extractor(mut self, extractor: std::sync::Arc<dyn crate::ner_seam::NerExtractor>) -> Self {
        self.ner_extractor = Some(extractor);
        self
    }
}
