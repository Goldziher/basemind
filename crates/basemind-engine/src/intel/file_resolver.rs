//! The per-file resolution seam: one interface the core's built-in engines and a component helper
//! both implement.
//!
//! `resolve_file` is today's whole per-file engine: it picks oxc, a stack graph or `locals` for the
//! file and never fails. [`FileResolver`] is that boundary as a value, so the resolve pass can hold
//! the built-in engines today and a helper proxy later without knowing which it has (ADR-0063,
//! #847). A resolver is infallible like `resolve_file`: a language it cannot handle yields facts
//! with no edges, and a panic is contained by the caller.
//!
//! The seam is injectable at [`crate::intel::resolve_pass::resolve_source`] and the compute path
//! that takes it; the pass entry points and the scan's resolve warm-up still pass [`BUILT_IN`], and
//! a second resolver is only safe once the resolve cache key carries the engine identity the epic
//! adds in #848/#853 (otherwise a warm-up would write built-in facts under a helper's key).

use std::path::Path;

use crate::intel::model::FileResolvedRefs;
use crate::lang::LangId;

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
    /// empty facts. The returned facts must carry `request.language`: the resolve cache key rejects
    /// a record whose language differs, so a resolver that reports its own detected language would
    /// miss on every lookup.
    fn resolve(&self, request: ResolveRequest<'_>) -> FileResolvedRefs;

    /// Resolve a group of files, one record each in request order.
    ///
    /// The default asks [`resolve`](Self::resolve) one file at a time, which is right for an
    /// in-process engine. A resolver that pays a round trip per call overrides this to send one
    /// request for the whole group (ADR-0063: a component helper batches up to 256 files or
    /// 8 MiB per call).
    fn resolve_batch(&self, requests: &[ResolveRequest<'_>]) -> Vec<FileResolvedRefs> {
        requests
            .iter()
            .map(|request| {
                self.resolve(ResolveRequest {
                    path: request.path,
                    language: request.language,
                    source: request.source,
                    precise: request.precise,
                })
            })
            .collect()
    }
}

/// How an out-of-process resolver reached a path outside its batch, mirroring the wire's
/// `ProbeClass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalClass {
    /// A regular file read or probed.
    File,
    /// A directory listing.
    Directory,
    /// A canonicalised path (`realpath`).
    Canonical,
    /// A symbolic link followed.
    Link,
}

/// What an out-of-process resolver observed at a path, mirroring the wire's `ProbeSeen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalSeen {
    /// The path does not exist.
    Absent,
    /// It exists but was not read for content.
    Present,
    /// Its content or listing was read; the 16-byte digest is `resolver_io`'s form.
    Hashed([u8; 16]),
    /// It changed while it was being read, so the observation proves nothing.
    Unstable,
}

/// One path a resolver read outside its batch: the host side of the protocol's `ProbeRecord`.
#[derive(Debug, Clone, Copy)]
pub struct ExternalObservation<'a> {
    /// The path as the resolver saw it: repository-relative, or absolute when it is outside the
    /// repository.
    pub path: &'a Path,
    /// How the resolver reached it.
    pub class: ExternalClass,
    /// What it saw there.
    pub seen: ExternalSeen,
}

/// Fold one out-of-process read into the open resolver recording, so the incremental re-stitch
/// covers the inputs a component helper used exactly as it covers an in-process engine's
/// (ADR-0063, #848). Ignored when no recording is open.
pub fn note_external_read(observation: ExternalObservation<'_>) {
    use crate::intel::resolver_io::{self, Class, Seen};
    let class = match observation.class {
        ExternalClass::File => Class::File,
        ExternalClass::Directory => Class::Dir,
        ExternalClass::Canonical => Class::Canon,
        ExternalClass::Link => Class::Link,
    };
    let seen = match observation.seen {
        ExternalSeen::Absent => Seen::Absent,
        ExternalSeen::Present => Seen::Present,
        ExternalSeen::Hashed(hash) => Seen::Hashed(hash),
        ExternalSeen::Unstable => Seen::Unstable,
    };
    resolver_io::note_external(class, observation.path, seen);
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
