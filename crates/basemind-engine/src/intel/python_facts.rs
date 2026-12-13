//! Python imports, exports and re-exports from ruff (feature `code-intel-python`).
//!
//! The tree-sitter queries of [`super::stackgraph`] see only the statements that sit directly under
//! the module node, so a definition guarded by `if`, `try`/`except ImportError`, `with`, `for` or
//! `match` was invisible to the cross-file join and `from m import *` bound nothing. The facts here
//! come from [`super::python_semantic`], which walks the module with ruff's scopes and bindings; its
//! module documents what counts as an export, an import and a re-export.
//!
//! A file ruff cannot parse yields `None` and the caller keeps the tree-sitter facts.

use ruff_python_parser::parse_module;

use super::model::{FileResolvedRefs, ResolveEngine};
use super::python_semantic::{Analysis, analyze};

/// Replace the import, export and re-export facts of `out` with those of the Python `source`.
/// Returns `false` and leaves `out` untouched when `source` is not valid UTF-8 or does not parse.
pub(crate) fn populate(source: &[u8], out: &mut FileResolvedRefs) -> bool {
    let Some(analysis) = analysis_of(source, false) else {
        return false;
    };
    out.imports = analysis.imports;
    out.exports = analysis.exports;
    out.reexports = analysis.reexports;
    true
}

/// The facts of the Python `source` under `[code_intel] python_resolver = "ruff"`: intra-file edges
/// from ruff's name resolution beside the imports, exports and re-exports. `None` when `source` is
/// not valid UTF-8 or does not parse, so the caller resolves the file with the stack-graph engine.
pub(crate) fn resolve(language: &str, source: &[u8]) -> Option<FileResolvedRefs> {
    let analysis = analysis_of(source, true)?;
    let mut out = FileResolvedRefs::new(language);
    out.engine = Some(ResolveEngine::Ruff);
    out.intra = analysis.intra;
    out.imports = analysis.imports;
    out.exports = analysis.exports;
    out.reexports = analysis.reexports;
    Some(out)
}

fn analysis_of(source: &[u8], resolve_names: bool) -> Option<Analysis> {
    let text = std::str::from_utf8(source).ok()?;
    let parsed = parse_module(text).ok()?;
    Some(analyze(text, &parsed.syntax().body, resolve_names))
}

#[cfg(test)]
#[path = "python_facts_tests.rs"]
mod tests;
