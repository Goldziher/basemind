//! One module resolver for a store that two components back: the Python helper behind the seam's
//! own methods, and the Rust one behind [`ModuleResolver::for_language`].
//!
//! The engine holds a single resolver per store (ADR-0063). The cross-file stitch asks it for a
//! Python import directly and asks it for the helper of any other language by name, so adding a
//! language adds a child here and nothing to the engine. The per-pass bookkeeping (`begin_pass`,
//! the corpus, a required component's failure) fans out to every child, so a scan reports whichever
//! helper fell back.

use std::sync::Arc;

use basemind_engine::intel::model::ImportEdge;
use basemind_engine::intel::module_seam::{ModuleAnswer, ModuleResolver};
use basemind_engine::path::RelPath;

/// The language the Rust child answers for, as the scanner's language id.
const RUST: &str = "rust";

/// A Python resolver, when one is installed, beside the Rust one.
pub(crate) struct RoutedResolver {
    python: Option<Arc<dyn ModuleResolver>>,
    rust: Arc<dyn ModuleResolver>,
}

impl RoutedResolver {
    /// The Python child (`None` leaves Python to the engine in the core) and the Rust child.
    pub(crate) fn new(python: Option<Arc<dyn ModuleResolver>>, rust: Arc<dyn ModuleResolver>) -> Self {
        Self { python, rust }
    }

    fn children(&self) -> impl Iterator<Item = &Arc<dyn ModuleResolver>> {
        self.python.iter().chain(std::iter::once(&self.rust))
    }
}

impl ModuleResolver for RoutedResolver {
    fn resolve(&self, importer: &str, import: &ImportEdge) -> ModuleAnswer {
        self.python
            .as_ref()
            .map_or_else(ModuleAnswer::none, |python| python.resolve(importer, import))
    }

    fn resolve_submodule(&self, importer: &str, package: Option<&RelPath>, import: &ImportEdge) -> ModuleAnswer {
        self.python.as_ref().map_or_else(ModuleAnswer::none, |python| {
            python.resolve_submodule(importer, package, import)
        })
    }

    fn for_language(&self, language: &str) -> Option<Arc<dyn ModuleResolver>> {
        (language == RUST).then(|| Arc::clone(&self.rust))
    }

    fn wants_corpus(&self) -> bool {
        self.children().any(|child| child.wants_corpus())
    }

    fn prime(&self, files: &[String]) {
        for child in self.children().filter(|child| child.wants_corpus()) {
            child.prime(files);
        }
    }

    fn begin_pass(&self) {
        for child in self.children() {
            child.begin_pass();
        }
    }

    fn required(&self) -> bool {
        self.children().any(|child| child.required())
    }

    fn failure(&self) -> Option<String> {
        let reasons: Vec<String> = self.children().filter_map(|child| child.failure()).collect();
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }
}

#[cfg(test)]
#[path = "routed_tests.rs"]
mod tests;
