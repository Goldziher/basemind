//! The persisted per-file resolution cache: which resolution output may be reused, and under what key.
//!
//! ## What is cached, and why that part is safe
//!
//! [`resolve_file`](crate::intel::resolve::resolve_file) is a pure function of one file: its bytes,
//! its language, the `precise_resolution` switch, the `[code_intel] proto_resolver` choice (`.proto`
//! files only), and (JS/TS only) the dialect its extension picks.
//! It reads no other file. Its output ([`FileResolvedRefs`]: intra-file edges from the stack-graph /
//! oxc / `locals` engines plus the file's own import, export and re-export lists) is therefore
//! cached in the file's `.rref` blob, keyed by
//!
//! | key part | where it lives |
//! |---|---|
//! | content hash | the blob's file name |
//! | language | `FileResolvedRefs::language` |
//! | `precise` switch | `FileResolvedRefs::precise` |
//! | Python resolver mode | `FileResolvedRefs::python_resolver` (Python blobs only) |
//! | JS/TS dialect | `FileResolvedRefs::dialect` |
//! | [`RESOLVER_VERSION`] | `FileResolvedRefs::resolve_epoch` |
//! | `.tsg` ruleset stamp, mixed with the `proto_resolver` choice for `.proto`, the Solidity engine or the Lua engine | `FileResolvedRefs::ruleset` |
//!
//! A blob whose stamps differ from the requested key is a miss and is overwritten. A blob that
//! cannot be read or decoded (torn, truncated, wrong schema) is also a miss, never an error: the pass
//! recomputes and rewrites it. A file that yields no facts is cached too, as an empty blob, so the
//! files that resolve to nothing (or that the engines cannot parse) are not re-analysed on every scan.
//!
//! ## What is deliberately not cached here
//!
//! Everything that depends on other files: the cross-file join (an importer's `ImportEdge` to the
//! export it binds to), the module-edge stitch, workspace roots, `tsconfig.json` / `package.json` /
//! `Cargo.toml` lookups and the facts catalogue's re-export hops. Those inputs change without the
//! importer's bytes changing, so the pass recomputes the join on every scan (and the incremental
//! pass re-stitches the importers of changed paths, see `resolve_pass`). They run over the cached
//! facts, which is cheap next to building a stack graph.
//!
//! One result is time-dependent: the stack-graph engine abandons a file that exceeds its wall-clock
//! budget and the pass falls back to `locals` facts. That fallback is cached like any other result;
//! bump [`RESOLVER_VERSION`](crate::intel::model::RESOLVE_EPOCH) to recompute such files. An edit to a
//! stack-graph ruleset needs no bump: the ruleset stamp of its language is part of the key.

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::config::PythonResolver;
use crate::intel::model::{FileResolvedRefs, RESOLVE_EPOCH};
use crate::intel::python_resolver;
use crate::lang::LangId;
use crate::store::{Store, StoreError};
use crate::store_blob::ResolvedBlobHandle;

/// The resolver version half of the cache key: bump [`RESOLVE_EPOCH`] when an engine change (oxc,
/// the vendored `.tsg` rules, a `locals` query, the import/export queries) alters what an unchanged
/// file resolves to. Every blob stamped with an older version then misses.
pub const RESOLVER_VERSION: u16 = RESOLVE_EPOCH;

/// The stamp of what resolves `lang`'s files: the stack-graph ruleset it resolves with, or for
/// Solidity and Lua the engine `[code_intel] solidity_resolver` or `lua_resolver` selects; `0` for a language with neither.
pub(crate) fn ruleset_stamp(lang: LangId) -> u32 {
    #[cfg(feature = "code-intel-php")]
    if lang == "php" {
        return crate::intel::php_mago::stamp();
    }
    #[cfg(feature = "code-intel-ruby")]
    if lang == "ruby" {
        return crate::intel::ruby_prism::stamp();
    }
    if lang == "solidity" {
        return solidity_stamp();
    }
    let stamp = stack_ruleset_stamp(lang);
    #[cfg(feature = "code-intel-starlark")]
    if lang == "starlark" && crate::intel::starlark_facts::engine_selected() {
        return crate::intel::starlark_facts::engine_stamp(stamp);
    }
    if lang == "proto" {
        return crate::intel::resolve::proto_stamp(stamp, crate::intel::resolve::proto_resolver());
    }
    #[cfg(feature = "code-intel-lua")]
    if lang == "lua" {
        return crate::intel::resolve_lua::stamp(stamp);
    }
    stamp
}

/// One stamp over every ruleset and the Solidity, Lua, PHP and Ruby engines; `0` when none is compiled in.
pub(crate) fn rulesets_stamp() -> u32 {
    let stamp = stack_rulesets_stamp() ^ solidity_stamp() ^ ruleset_stamp("proto");
    #[cfg(feature = "code-intel-php")]
    let stamp = stamp ^ crate::intel::php_mago::stamp();
    #[cfg(feature = "code-intel-lua")]
    let stamp = stamp ^ crate::intel::resolve_lua::stamp(0);
    #[cfg(feature = "code-intel-ruby")]
    let stamp = stamp ^ crate::intel::ruby_prism::stamp();
    stamp
}

#[cfg(feature = "code-intel-solidity")]
fn solidity_stamp() -> u32 {
    crate::intel::slang::stamp()
}

#[cfg(not(feature = "code-intel-solidity"))]
fn solidity_stamp() -> u32 {
    0
}

#[cfg(feature = "code-intel-stack")]
fn stack_ruleset_stamp(lang: LangId) -> u32 {
    crate::intel::stackgraph::ruleset_stamp(lang)
}

#[cfg(not(feature = "code-intel-stack"))]
fn stack_ruleset_stamp(_lang: LangId) -> u32 {
    0
}

#[cfg(feature = "code-intel-stack")]
fn stack_rulesets_stamp() -> u32 {
    crate::intel::stackgraph::rulesets_stamp()
}

#[cfg(not(feature = "code-intel-stack"))]
fn stack_rulesets_stamp() -> u32 {
    0
}

/// What one lookup found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// A blob with the requested key was read; the engines did not run.
    Hit,
    /// No usable blob: the engines ran (or the file could not be read) and the result was stored.
    Miss,
}

/// The identity of one file's cacheable resolution output.
#[derive(Clone, Debug)]
pub(crate) struct CacheKey<'a> {
    pub hash_hex: &'a str,
    pub lang: LangId,
    pub precise: bool,
    /// The `[code_intel] python_resolver` of a Python file; the default for every other language.
    pub python_resolver: PythonResolver,
    /// Lower-cased extension for JS/TS (which picks module/script and JSX parsing), empty otherwise.
    pub dialect: String,
    pub version: u16,
    /// The stamp of the language's `.tsg` ruleset, `0` when it has none.
    pub ruleset: u32,
}

impl<'a> CacheKey<'a> {
    /// The key of the file with content hash `hash_hex`, language `lang` and extension `ext`,
    /// under the current [`RESOLVER_VERSION`].
    pub(crate) fn new(hash_hex: &'a str, lang: LangId, precise: bool, ext: Option<&str>) -> Self {
        let dialect = match lang {
            "javascript" | "typescript" | "tsx" => ext.map(str::to_ascii_lowercase).unwrap_or_default(),
            _ => String::new(),
        };
        Self {
            hash_hex,
            lang,
            precise,
            python_resolver: python_resolver::stamp_for(lang, python_resolver::active()),
            dialect,
            version: RESOLVER_VERSION,
            ruleset: ruleset_stamp(lang),
        }
    }

    /// Whether `refs` was computed under exactly this key.
    fn accepts(&self, refs: &FileResolvedRefs) -> bool {
        refs.language == self.lang
            && refs.precise == self.precise
            && refs.python_resolver == self.python_resolver
            && refs.dialect == self.dialect
            && refs.resolve_epoch == self.version
            && refs.ruleset == self.ruleset
    }

    /// Record this key's stamps on freshly computed facts.
    pub(crate) fn stamp(&self, refs: &mut FileResolvedRefs) {
        refs.precise = self.precise;
        refs.python_resolver = self.python_resolver;
        refs.dialect.clone_from(&self.dialect);
        refs.resolve_epoch = self.version;
        refs.ruleset = self.ruleset;
    }
}

/// Where cached facts live: the [`Store`] itself, or a [`ResolvedBlobHandle`] for a thread that may
/// not borrow it. Both read and write the same blobs.
pub(crate) trait ResolvedBlobs {
    /// The facts stored under `hash_hex`, if any.
    fn read_resolved(&self, hash_hex: &str) -> Result<Option<FileResolvedRefs>, StoreError>;
    /// Store `refs` under `hash_hex`, replacing what is there.
    fn write_resolved(&self, hash_hex: &str, refs: &FileResolvedRefs) -> Result<(), StoreError>;
}

impl ResolvedBlobs for Store {
    fn read_resolved(&self, hash_hex: &str) -> Result<Option<FileResolvedRefs>, StoreError> {
        self.read_resolved_by_hex(hash_hex)
    }

    fn write_resolved(&self, hash_hex: &str, refs: &FileResolvedRefs) -> Result<(), StoreError> {
        self.write_resolved_hex(hash_hex, refs)
    }
}

impl ResolvedBlobs for ResolvedBlobHandle {
    fn read_resolved(&self, hash_hex: &str) -> Result<Option<FileResolvedRefs>, StoreError> {
        self.read(hash_hex)
    }

    fn write_resolved(&self, hash_hex: &str, refs: &FileResolvedRefs) -> Result<(), StoreError> {
        self.write(hash_hex, refs)
    }
}

/// `key`'s cached facts, or `None` on any miss: no blob, a different key, or an unreadable blob.
pub(crate) fn lookup(blobs: &impl ResolvedBlobs, key: &CacheKey<'_>) -> Option<FileResolvedRefs> {
    match blobs.read_resolved(key.hash_hex) {
        Ok(Some(refs)) if key.accepts(&refs) => Some(refs),
        Ok(_) => None,
        Err(error) => {
            tracing::debug!(%error, "resolve cache: unreadable entry, recomputing");
            None
        }
    }
}

/// The facts for `key`: the cached ones when present, else whatever `compute` yields, stamped with
/// the key and stored. `compute` is the engine boundary (it reads the source and runs the
/// resolver); it is not called on a hit. A failed store is logged and costs only a later recompute.
pub(crate) fn resolve_cached(
    blobs: &impl ResolvedBlobs,
    key: &CacheKey<'_>,
    compute: impl FnOnce() -> Option<FileResolvedRefs>,
) -> (Option<FileResolvedRefs>, Outcome) {
    if let Some(hit) = lookup(blobs, key) {
        return (Some(hit), Outcome::Hit);
    }
    let Some(mut computed) = compute() else {
        return (None, Outcome::Miss);
    };
    key.stamp(&mut computed);
    if let Err(error) = blobs.write_resolved(key.hash_hex, &computed) {
        tracing::debug!(%error, "resolve cache: could not store the entry");
    }
    (Some(computed), Outcome::Miss)
}

/// Hit and miss counts of one resolve pass, shared by the compute workers.
#[derive(Default)]
pub(crate) struct Tally {
    hits: AtomicUsize,
    misses: AtomicUsize,
}

impl Tally {
    pub(crate) fn record(&self, outcome: Outcome) {
        let counter = match outcome {
            Outcome::Hit => &self.hits,
            Outcome::Miss => &self.misses,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Cache hits and misses recorded so far.
    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.hits.load(Ordering::Relaxed), self.misses.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
#[path = "resolve_cache_tests.rs"]
mod tests;
