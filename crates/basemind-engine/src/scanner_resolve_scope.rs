//! When a scoped pass has nothing for the resolve lane.
//!
//! The resolve lane re-resolves the changed code files and re-stitches their importers, then the
//! cross-file and module joins run over the catalogue. A pass that only wrote vectors for documents
//! (the batches of a resumed embedding pass) changes no code file, so the lane has nothing to
//! rebuild; running it anyway made every 32-document batch pay for the whole tree's join.

/// What a scoped pass touched, as far as the resolve lane can see.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ResolveTouch {
    /// The pass was asked to re-resolve even though no byte changed.
    pub(crate) force_resolve: bool,
    /// Code files the pass re-extracted.
    pub(crate) code_updated: usize,
    /// Indexed code files the pass removed.
    pub(crate) removed: usize,
    /// Unindexed paths a resolver probed that the pass touched.
    pub(crate) other: usize,
    /// A configured external index was rebuilt.
    pub(crate) external_touched: bool,
    /// A path of the pass is one a resolver consulted.
    pub(crate) probed_rels: bool,
}

impl ResolveTouch {
    /// Whether the resolve lane would rebuild nothing: no code file changed or left, and nothing a
    /// resolver read moved.
    pub(crate) fn skips_resolve(self) -> bool {
        !self.force_resolve
            && self.code_updated == 0
            && self.removed == 0
            && self.other == 0
            && !self.external_touched
            && !self.probed_rels
    }
}

#[cfg(test)]
#[path = "scanner_resolve_scope_tests.rs"]
mod tests;
