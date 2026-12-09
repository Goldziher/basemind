//! The module-resolution seam: one interface the core's built-in import resolver and a component
//! helper both implement.
//!
//! The cross-file stitch turns an importer's specifier into a target file before it joins the
//! imported name against that file's exports (`crate::intel::xfile`). For Python that is
//! `crate::intel::resolver::SpecifierResolver`'s Python arm, which today asks ty's module
//! resolver and falls back to path arithmetic. [`ModuleResolver`] is that boundary as a value, so
//! the same arm can ask an out-of-process component first without knowing which it has
//! (ADR-0063, #853).
//!
//! A resolver answers one file or nothing, never fails: a specifier it does not cover is a miss,
//! and the arm falls through to the engine compiled into the core. Every path it consulted comes
//! back with the answer, which the arm folds into the stitch's probe set so an incremental
//! re-stitch re-reads exactly the inputs the answer depended on.

use crate::intel::model::ImportEdge;
use crate::path::RelPath;

/// One answer: the target file, or nothing, plus every repository-relative path the resolver
/// consulted on the way — files and directory listings, hit or miss. `""` is the repository root.
pub struct ModuleAnswer {
    /// The file the lookup names, or `None` when it names nothing the stitch may use.
    pub target: Option<RelPath>,
    /// The paths the answer depended on, recorded into the stitch's probe set.
    pub reads: Vec<String>,
}

impl ModuleAnswer {
    /// A miss that consulted nothing.
    #[must_use]
    pub fn none() -> Self {
        Self {
            target: None,
            reads: Vec::new(),
        }
    }

    /// `target`, having consulted `reads`.
    #[must_use]
    pub fn hit(target: RelPath, reads: Vec<String>) -> Self {
        Self {
            target: Some(target),
            reads,
        }
    }
}

/// A module-resolution engine the stitch can ask before the ones compiled into the core.
///
/// Implementations are synchronous and infallible like the built-in resolver: an engine that
/// cannot answer returns [`ModuleAnswer::none`] (or a miss carrying the paths it tried), and a
/// panic is contained by the caller. Both methods take the importer and the extractor's own
/// `ImportEdge`, so a helper needs no engine state of its own.
pub trait ModuleResolver: Send + Sync {
    /// Resolve `import`'s specifier, relative to `importer` (a repo-relative forward-slashed path).
    fn resolve(&self, importer: &str, import: &ImportEdge) -> ModuleAnswer;

    /// Resolve `import`'s imported name as a submodule of the module it names: a Python
    /// `from . import views` imports `views.py`. `package` is the file the module itself resolved
    /// to, when the host already knows it.
    fn resolve_submodule(&self, importer: &str, package: Option<&RelPath>, import: &ImportEdge) -> ModuleAnswer;

    /// Start resolving a new importer, before its first call. A resolver that caches per importer
    /// state resets it here; the default does nothing.
    fn begin_importer(&self) {}
}

#[cfg(test)]
#[path = "module_seam_tests.rs"]
mod tests;
