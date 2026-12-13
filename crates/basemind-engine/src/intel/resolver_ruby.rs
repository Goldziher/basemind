//! Ruby constant resolution for the cross-file stitch (feature `code-intel-ruby`).
//!
//! An import of the Ruby engine ([`crate::intel::ruby_prism`]) names a class, module or constant by
//! a candidate fully qualified name (`Billing::Invoice`), or a method of one by the owner's name with
//! the method in `imported` (`Billing::Invoice#total`). The file defining it is found the way
//! Zeitwerk finds it: `billing/invoice.rb` under an autoload root (`[code_intel] ruby_autoload_paths`),
//! then the file of each enclosing namespace ([`crate::intel::module_ruby::autoload_candidates`]).
//! A name no root places is a gem or the standard library, so it resolves to `None`. A name that
//! resolves to the importer itself resolves to `None` too: the file's own definitions are intra
//! edges, and the join would otherwise bind a definition to itself.
//!
//! Every candidate file consulted is recorded as a probe, so the incremental re-stitch finds the
//! importer when one of them appears.

use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

use super::{FsProbeCache, ProbeSet, probe_file};
use crate::intel::model::ImportEdge;
use crate::intel::module_ruby::autoload_candidates;
use crate::path::RelPath;

static AUTOLOAD_ROOTS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Set the autoload roots resolvers built from now on read.
pub(crate) fn configure(roots: &[String]) {
    *AUTOLOAD_ROOTS.write().unwrap_or_else(PoisonError::into_inner) = roots.to_vec();
}

/// Resolves Ruby constants to the files that define them.
#[derive(Default)]
pub struct RubyResolver {
    roots: Vec<String>,
    fs: Arc<FsProbeCache>,
}

impl RubyResolver {
    /// A resolver over the roots [`configure`] set.
    pub(crate) fn configured() -> Self {
        Self::with_roots(AUTOLOAD_ROOTS.read().unwrap_or_else(PoisonError::into_inner).clone())
    }

    pub(crate) fn with_roots(roots: Vec<String>) -> Self {
        Self {
            roots,
            fs: Arc::default(),
        }
    }

    /// This resolver, probing files through `fs`, a cache shared with other resolvers.
    pub(crate) fn with_fs(self, fs: Arc<FsProbeCache>) -> Self {
        Self { fs, ..self }
    }

    /// The file defining `import`'s constant, or `None` when no root places it or it is the importer.
    pub(crate) fn resolve(
        &self,
        root: &Path,
        importer_rel: &str,
        import: &ImportEdge,
        probes: &mut ProbeSet,
    ) -> Option<RelPath> {
        let constant = import.specifier.trim_start_matches("::");
        if constant.is_empty() {
            return None;
        }
        let hit = autoload_candidates(&self.roots, constant)
            .into_iter()
            .find_map(|candidate| probe_file(root, &root.join(candidate), probes, &self.fs))?;
        (hit.as_str() != Some(importer_rel)).then_some(hit)
    }
}

#[cfg(test)]
#[path = "resolver_ruby_tests.rs"]
mod tests;
