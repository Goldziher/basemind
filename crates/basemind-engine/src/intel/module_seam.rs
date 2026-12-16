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

    /// The engine this resolver routes `language` (a TSLP pack name) lookups to, when it holds one
    /// per language. A host that backs several components with one resolver (the Python module
    /// resolver and the Rust one) answers here, so each language's stitch asks only its own engine;
    /// the resolver's own [`Self::resolve`] is the Python path. The default routes nothing.
    fn for_language(&self, _language: &str) -> Option<std::sync::Arc<dyn ModuleResolver>> {
        None
    }

    /// Whether this engine answers over a corpus that must be sent before a resolution pass. The
    /// default is `false`: an in-process engine reads the index directly.
    fn wants_corpus(&self) -> bool {
        false
    }

    /// Send the repository's indexed files, once before a pass. The stitch calls this only when
    /// [`Self::wants_corpus`] is `true`, and before any concurrent [`Self::resolve`] call, so an
    /// implementation may replace its corpus without locking it.
    fn prime(&self, _files: &[String]) {}

    /// Start one resolution pass. Stateful implementations reset their per-pass record here, so a
    /// store reused by the watcher does not report a failure from an earlier pass. The default is a
    /// no-op for the engines compiled into the core.
    fn begin_pass(&self) {}

    /// Whether a miss is a failure the scan must report, not a fallback. The host sets this from
    /// `[components] on_missing = "fail"`.
    fn required(&self) -> bool {
        false
    }

    /// Why the last lookup could not be answered by this engine, when it is [`Self::required`].
    /// `None` when every lookup it received was answered (or it received none).
    fn failure(&self) -> Option<String> {
        None
    }
}

/// A host's factory for the module resolver an installed component backs, keyed by the
/// workspace root (the repository whose `[components]` decides it).
pub type ResolverFactory = dyn Fn(&std::path::Path) -> Option<std::sync::Arc<dyn ModuleResolver>> + Send + Sync;

static HOST: std::sync::OnceLock<std::sync::Arc<ResolverFactory>> = std::sync::OnceLock::new();

/// Install the process-global component host. Called once by the binary; later calls are ignored,
/// and a library embedder that installs none gets the engines compiled into the core.
pub fn install_host(factory: std::sync::Arc<ResolverFactory>) {
    let _ = HOST.set(factory);
}

/// The module resolver `root`'s installed component backs, when a host was installed and answers.
#[must_use]
pub fn host_resolver(root: &std::path::Path) -> Option<std::sync::Arc<dyn ModuleResolver>> {
    HOST.get()?.as_ref()(root)
}

#[cfg(test)]
#[path = "module_seam_tests.rs"]
mod tests;
