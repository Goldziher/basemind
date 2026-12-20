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

/// Files whose precise resolution engine gave up, summarised for every surface over the facts.
pub mod degraded;
/// Grades the resolved edges of two engines against each other for the precision gate's dump.
pub mod edge_diff;
/// Opt-in use of indexes built by a language's own indexer: discovery, toolchain detection, the runner and staleness.
pub mod external_index;
pub mod file_resolver;
/// Spike #827: Terraform address references resolved with `hcl-edit` (feature `code-intel-hcl-spike`).
#[cfg(feature = "code-intel-hcl-spike")]
pub mod hcl_spike;
/// Imports, exports and name-based import uses of the languages whose `locals` query binds no import (Swift, Scala).
#[cfg(feature = "code-intel-stack")]
pub(crate) mod import_use_facts;
/// The wildcard imports of Kotlin (`import a.b.*`) and Rust (`use a::b::*;`) as module-only imports with the uses no definition binds.
#[cfg(feature = "code-intel-stack")]
pub(crate) mod import_use_wildcards;
#[cfg(feature = "code-intel-js")]
pub mod js;
pub mod model;
/// Directory listings, source reads and declaration scans shared by the file-level resolvers.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_decl;
/// Go file-level module resolution (import path → the package's files), for the import graph.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_go;
/// GraphQL schema and document references bound across the files of a schema root (feature
/// `code-intel-graphql`).
#[cfg(feature = "code-intel-graphql")]
pub(crate) mod module_graphql;
/// The pure core of the GraphQL join: one schema root's definitions and a file's references to them.
#[cfg(feature = "code-intel-graphql")]
pub(crate) mod module_graphql_analysis;
/// The import join of Rust and Kotlin: an imported name bound to the export of that name in the file
/// its module resolver mapped the import to.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_import_join;
/// Java file-level module resolution (`import` names, wildcards and the importer's package → `.java` files).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_java;
/// Lua `require` resolution (a dotted module name → the `.lua` or `init.lua` file).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_lua;
/// C#, Kotlin and Scala import resolution over a namespace-to-files index of the L1 rows.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_namespaces;
/// PHP `use` resolution: PSR-4 roots from `composer.json`, then the namespace index.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_php;
/// Protocol Buffers import resolution (`import "a/b.proto"` → the file under a source root).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_proto;
/// File-level module resolution for every language whose imports name files: each importer's
/// file-edge and probe rows, written from its L1 outline with no binding join.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_resolver;
/// Ruby `require_relative` and `require` resolution.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_ruby;
/// Rust file-level module resolution (`mod` and `use` paths → module files), for the import graph.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_rust;
/// What a `Cargo.toml` tells the Rust module resolver: target roots, dependencies, workspace paths.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_rust_crates;
/// The seam a downloadable module resolver implements, and the answer shape the stitch folds into
/// its probe set (ADR-0063): the built-in Python arm asks the component first, then the engine
/// compiled into the core.
pub mod module_seam;
/// Shell `source ./lib.sh` resolution (a literal script path → the script file).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_shell;
/// Solidity `import` resolution: relative paths, remappings, library directories and `node_modules`.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_solidity;
/// Starlark `load()` label resolution (`//pkg:file.bzl` → the file).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_starlark;
/// Swift `import Foo` resolution to the files of the SwiftPM target `Foo`.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_swift;
/// Terraform and HCL module `source` resolution (a relative directory → the module's files), and the
/// module-directory join that binds a file's unbound references to the declarations of its siblings.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) mod module_terraform;
/// PHP names resolved by mago's names tier.
#[cfg(feature = "code-intel-php")]
pub(crate) mod php_mago;
/// PHP method calls bound to the methods of statically known classes (`php_resolver = "mago-typed"`).
#[cfg(feature = "code-intel-php")]
mod php_mago_members;
/// Protocol Buffers resolution facts: declarations and references read from a `protox-parse` descriptor.
#[cfg(feature = "code-intel-proto")]
pub(crate) mod proto_facts;
/// The import join of Protocol Buffers: unbound type references bound by protoc's lookup order.
#[cfg(feature = "code-intel-proto")]
pub(crate) mod proto_join;
/// Python imports, exports and star re-exports from ruff's parser (feature `code-intel-python`).
#[cfg(feature = "code-intel-python")]
pub(crate) mod python_facts;
/// Python resolution through ty (feature `code-intel-ty`): the engine seam, the `hybrid` merge
/// policy and the per-worker memory budget.
#[cfg(feature = "code-intel-ty")]
pub mod python_hybrid;
/// The process-wide `[code_intel] python_resolver` mode of a scan.
pub mod python_resolver;
/// Python scopes, bindings and name resolution from ruff's semantic model (feature `code-intel-python`).
#[cfg(feature = "code-intel-python")]
pub(crate) mod python_semantic;
pub mod resolve;
/// The persisted per-file resolution cache: key, validity check and the read-or-compute entry point.
pub(crate) mod resolve_cache;
pub(crate) mod resolve_flush;
/// Lua name uses bound to their declarations by the EmmyLua analyzer (feature `code-intel-lua`).
#[cfg(feature = "code-intel-lua")]
pub mod resolve_lua;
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
/// Ruby references resolved by a basemind-owned resolver on the `ruby-prism` parser.
#[cfg(feature = "code-intel-ruby")]
pub(crate) mod ruby_prism;
/// The syntax walk of the Ruby engine: locals, constants, definitions, ancestors and calls.
#[cfg(feature = "code-intel-ruby")]
mod ruby_prism_walk;
/// SCIP index ingestion (feature `code-intel-scip`): definition and reference edges from a language's own indexer.
#[cfg(feature = "code-intel-scip")]
pub mod scip;
/// Solidity reference resolution with Slang's binding graph (feature `code-intel-solidity`).
#[cfg(feature = "code-intel-solidity")]
pub(crate) mod slang;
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
/// Starlark names resolved over `starlark_syntax`'s parse tree (feature `code-intel-starlark`); the
/// stack-graph rules stay the fallback.
#[cfg(feature = "code-intel-starlark")]
pub(crate) mod starlark_facts;
/// The ty database one resolve worker reuses across Python files (feature `code-intel-ty`).
#[cfg(feature = "code-intel-ty")]
mod ty_db;
/// The ty-backed Python name and attribute engine (feature `code-intel-ty`).
#[cfg(feature = "code-intel-ty")]
pub mod ty_engine;
/// Cross-file resolution stitch (importer binding → resolved target export), run once at the end
/// of the scanner's resolve pass. Resolves each importer's specifiers via the per-language
/// [`resolver::SpecifierResolver`], so it covers any language with a compiled-in resolver (JS/TS
/// under `code-intel-js`; Python/Java under `code-intel-stack`).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub mod xfile;
