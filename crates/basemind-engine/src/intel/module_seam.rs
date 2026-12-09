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
//! and the arm falls through to the engine compiled into the core. Every probe path it consulted
//! comes back with the answer — the candidate files it tried and the directories it listed, in the
//! same form the built-in resolvers record — and the arm folds them into the stitch's probe set,
//! which is what an incremental re-stitch re-reads. A path it reports that the built-in resolver
//! would not is extra work, never a wrong answer; an omitted one leaves that importer stale until
//! the next wholesale pass, so the implementer contract is to report every candidate it looked at.

use crate::intel::model::ImportEdge;
use crate::path::RelPath;

/// One answer: the target file, or nothing, plus every repository-relative probe path the resolver
/// consulted on the way — candidate files and the directories it listed, hit or miss.
#[derive(Debug, Clone)]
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

    /// A miss that tried `reads`.
    #[must_use]
    pub fn missed(reads: Vec<String>) -> Self {
        Self { target: None, reads }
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
/// Implementations are synchronous, infallible and stateless: an engine that cannot answer returns
/// [`ModuleAnswer::none`] (or [`ModuleAnswer::missed`] with the paths it tried). A panic is not
/// contained per lookup — the resolve pass is the enclosing lane, so one aborting lookup degrades
/// the whole pass — and an implementation must therefore turn every failure into a miss. Both
/// methods take everything they need (the importer, the import, the package file) because the
/// stitch calls them concurrently from rayon workers and re-checks re-export hops without any
/// per-importer notification.
pub trait ModuleResolver: Send + Sync {
    /// Resolve `import`'s specifier, relative to `importer` (a repo-relative forward-slashed path).
    fn resolve(&self, importer: &str, import: &ImportEdge) -> ModuleAnswer;

    /// Resolve `import`'s imported name as a submodule of the module it names: a Python
    /// `from . import views` imports `views.py`. `package` is the file the module itself resolved
    /// to, when the host already knows it.
    fn resolve_submodule(&self, importer: &str, package: Option<&RelPath>, import: &ImportEdge) -> ModuleAnswer;
}

#[cfg(test)]
#[path = "module_seam_tests.rs"]
mod tests;
