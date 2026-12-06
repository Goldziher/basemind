//! Code-intelligence engines: scope- and import-resolved navigation.
//!
//! Each submodule is a per-ecosystem resolution engine, gated on the crate feature that pulls
//! its backing library. Unlike the tree-sitter code-map, these engines run their *own* parser
//! for the target language and produce resolved reference/definition edges that the scanner's
//! second pass persists into the `refs_by_def` index.
//!
//! - `js` (feature `code-intel-js`) — JavaScript/TypeScript via oxc (`oxc_semantic` +
//!   `oxc_resolver`). Self-contained: needs no tree-sitter grammar.
//!
//! The grammar-native intra-file layer (tree-sitter `locals`) lives in
//! [`crate::extract::locals`] and needs no feature flag.

#[cfg(feature = "code-intel-js")]
pub mod js;
pub mod model;
/// C# file-level module resolution (`using` namespaces and the importer's namespaces → `.cs` files).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_csharp;
/// Directory listings, source reads and declaration scans shared by the Java and C# resolvers.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_decl;
/// Go file-level module resolution (import path → the package's files), for the import graph.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_go;
/// Java file-level module resolution (`import` names, wildcards and the importer's package → `.java` files).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_java;
/// Protocol Buffers import resolution (`import "a/b.proto"` → the file under a source root).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_proto;
/// File-level module resolution for Rust and Go: each importer's file-edge and probe rows, written
/// from its L1 outline with no binding join.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_resolver;
/// Rust file-level module resolution (`mod` and `use` paths → module files), for the import graph.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_rust;
/// What a `Cargo.toml` tells the Rust module resolver: target roots, dependencies, workspace paths.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_rust_crates;
/// Shell `source ./lib.sh` resolution (a literal script path → the script file).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_shell;
/// Starlark `load()` label resolution (`//pkg:file.bzl` → the file).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_starlark;
/// Terraform and HCL module `source` resolution (a relative directory → the module's files).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_terraform;
pub mod resolve;
/// The persisted per-file resolution cache: key, validity check and the read-or-compute entry point.
pub(crate) mod resolve_cache;
pub(crate) mod resolve_pass;
/// Chunk layout for the resolve pass: same-content files share one resolution, heaviest first.
pub(crate) mod resolve_schedule;
/// Which resolve pass a working-tree scan may run: skipped, incremental or wholesale.
pub mod resolve_state;
/// Resolves files beside the extract phase, warming the per-file cache the resolve pass reads.
pub(crate) mod resolve_stream;
/// The byte bounds of the warm-up: queued source, the largest file, source resolving at once.
pub(crate) mod resolve_stream_budget;
/// Per-language module-specifier resolution (importer specifier → repo-relative target file),
/// shared by the cross-file stitch and its incremental re-stitch. JS/TS via oxc; Python/Java via
/// path arithmetic over conventional package/source-root layouts.
pub(crate) mod resolver;
/// Records the non-indexed files the resolvers read, so a scan can tell when the next pass would
/// see different input.
#[cfg_attr(not(any(feature = "code-intel-js", feature = "code-intel-stack")), allow(dead_code))]
pub(crate) mod resolver_io;
/// Stack-graph resolution engine (feature `code-intel-stack`): runs `.tsg` name-binding rules to
/// produce precise intra-file resolution for Python and Java, plus the import/export facts the
/// cross-file join consumes.
#[cfg(feature = "code-intel-stack")]
pub mod stackgraph;
/// Byte-bounded serial index staging for the resolve pass and the cross-file stitch, reporting to
/// the same process-wide staged-byte ledger the scanner's parallel path uses.
pub(crate) mod stage_budget;
/// Memory readings the resolve pass writes at its stage boundaries.
pub(crate) mod stage_memory;
/// Cross-file resolution stitch (importer binding → resolved target export), run once at the end
/// of the scanner's resolve pass. Resolves each importer's specifiers via the per-language
/// [`resolver::SpecifierResolver`], so it covers any language with a compiled-in resolver (JS/TS
/// under `code-intel-js`; Python/Java under `code-intel-stack`).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub mod xfile;
