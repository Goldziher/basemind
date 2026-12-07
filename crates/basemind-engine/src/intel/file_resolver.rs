//! The per-file resolution seam: one interface the core's built-in engines and a component helper
//! both implement.
//!
//! `resolve_file` is today's whole per-file engine: it picks oxc, a stack graph or `locals` for the
//! file and never fails. [`FileResolver`] is that boundary as a value, so the resolve pass can hold
//! the built-in engines today and a helper proxy later without knowing which it has (ADR-0063,
//! #847). A resolver is infallible like `resolve_file`: a language it cannot handle yields facts
//! with no edges, and a panic is contained by the caller.

use std::path::Path;

use crate::lang::LangId;
use crate::intel::model::FileResolvedRefs;

/// One file to resolve.
pub struct ResolveRequest<'a> {
    /// The file's absolute path, as the resolver sees it (imports may need the real path).
    pub path: &'a Path,
    /// The file's language.
    pub language: LangId,
    /// The file's bytes.
    pub source: &'a [u8],
    /// The `[code_intel] precise_resolution` master switch: a resolver may use a cheaper engine or
    /// no precise engine at all when it is off.
    pub precise: bool,
}

/// A per-file resolution engine: the built-in one, or a component helper behind the same seam.
pub trait FileResolver: Send + Sync {
    /// Compute the file's resolved references. Never fails; a language it does not cover yields
    /// empty facts.
    fn resolve(&self, request: ResolveRequest<'_>) -> FileResolvedRefs;
}

/// The engines compiled into the core: oxc, the stack graphs and tree-sitter `locals`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BuiltInResolver;

impl FileResolver for BuiltInResolver {
    fn resolve(&self, request: ResolveRequest<'_>) -> FileResolvedRefs {
        crate::intel::resolve::resolve_file(request.language, request.path, request.source, request.precise)
    }
}

/// The built-in resolver, for the call sites that do not yet take one from a host.
pub(crate) static BUILT_IN: BuiltInResolver = BuiltInResolver;

#[cfg(test)]
#[path = "file_resolver_tests.rs"]
mod tests;
