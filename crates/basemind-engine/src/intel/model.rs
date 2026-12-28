//! Persistent, engine-independent code-intelligence facts for a single file.
//!
//! These are the per-file **facts** the scanner's second pass caches as a content-addressed
//! `<hash>.rref.msgpack` blob: intra-file resolved edges plus this file's own import/export list.
//! They are a pure function of the file's bytes, its language, the `precise_resolution` switch, the
//! JS/TS dialect its extension picks and the resolver version, so a blob is reusable exactly when
//! all of those match (see [`crate::intel::resolve_cache`]) — a file whose key is unchanged skips
//! re-analysis on the next scan.
//!
//! What is deliberately NOT stored here is any *cross-file* resolved edge: the second pass
//! recomputes only the join (an importer's `ImportEdge` → the matching `ExportEdge` in the
//! resolved target file) each scan and writes the result straight to the Fjall `refs_by_def`
//! index. That keeps the blob valid even when an unchanged file's *dependency* moved.
//!
//! The model is unconditional (no feature gate): the tree-sitter `locals` engine
//! ([`crate::extract::locals`]) populates `intra` for any language, while the oxc engine
//! (`crate::intel::js`, `code-intel-js`) additionally fills `imports`/`exports`/`reexports` for JS/TS.

use serde::{Deserialize, Serialize};

pub use crate::config::PythonResolver;

/// Schema version for the resolution blob. Shares the single source of truth with the other
/// blobs so a bump wipes + rebuilds resolution alongside L1/L2.
pub use crate::extract::SCHEMA_VER;

/// Resolver epoch: what [`crate::extract::EXTRACT_EPOCH`] is to the outline blobs, for the
/// resolution blobs. Bump it when a resolver change alters the facts an UNCHANGED file should yield
/// without changing how they serialize; a blob stamped with an older epoch reads as absent, so the
/// resolve pass recomputes and overwrites it. Blobs written before the field existed read as `0`.
///
/// History:
/// - 1: JS/TS side-effect imports, namespace imports and re-exports are recorded as
///   [`ImportEdge::module_only`] imports.
/// - 2: Python `import a.b` records one import of the whole dotted module bound to `a`, and aliased
///   imports (`import a.b as n`, `from m import x as y`) record theirs bound to the alias.
/// - 3: JS/TS `export { a as b } from` and `export * from` re-exports are recorded as
///   [`ReexportEdge`]s, which the cross-file join follows through barrel files.
/// - 4: the blob is stamped with the `precise` switch and the JS/TS dialect it was computed under,
///   and a file that yields no facts is recorded as an empty blob instead of no blob.
/// - 5: a Python module-level assignment (`NAME = ...`) is recorded as an export.
/// - 6: the blob records the [`ResolveEngine`] that produced it and, when a precise engine gave
///   up on the file, the [`DegradedReason`].
/// - 7: Bash and C# files resolve through stack-graph rules instead of tree-sitter `locals`.
/// - 8: Starlark, HCL, Terraform, Go and Protocol Buffers files resolve through stack-graph rules.
/// - 9: the stack-graph rules shadow outer declarations correctly (scope-local definitions win over
///   the parent scope, statement order, parameters, comprehensions), so cached facts are recomputed.
/// - 10: Java `instanceof` pattern bindings resolve, and enum, record and interface bodies resolve
///   their own members and `this`.
///   Also: C# qualified namespace names (`namespace A.B.C`) define each segment, and qualified type names and
///   `using` directives of three and four segments resolve; the Go header fixtures pin shadowing initializers.
///   Also: Python `global` and `nonlocal` declarations bind their names to the module or enclosing
///   function scope, so cached Python facts are recomputed.
/// - 11: HCL and Terraform files record their declarations as exports (`var.x`, `local.x`,
///   `module.m`, `T.n`, `data.T.n`, `output.o`) and the references the file left unbound as
///   [`UnboundRef`]s, which the module-directory join binds across the files of a directory.
/// - 12: Go files record their top-level declarations (methods as `Type.Method`), their imports, their
///   `package` clause and the references the file left unbound (bare names, and `pkg.Name` through an
///   import) for the package join.
/// - 13: Starlark files record each `load()` symbol as an import and their public globals as exports,
///   and shell files record their functions as exports and the commands they left unbound (when they
///   `source` a script), which the `source` join binds across the scripts of the closure.
/// - 22: GraphQL files bind the type, directive, field, argument and fragment names they use to
///   their definitions across the files of a schema root (`apollo-compiler`), and a GraphQL file the
///   parser rejects is recorded as degraded.
/// - 20: Solidity files resolve their `import` directives to file edges (relative paths, remappings,
///   library directories and `node_modules`), so cached Solidity facts are recomputed.
/// - 15: Rust files resolve through stack-graph rules instead of no engine, and record their top-level
///   items as exports and their `use` bindings and globs as imports.
/// - 25: Java files with a `static {}` block or a compact record constructor build instead of
///   degrading, constructor and varargs parameters, `for` headers with an omitted part and typed or
///   inferred lambda parameters bind, so cached Java facts are recomputed.
/// - 14: C files resolve through stack-graph rules and record their quoted `#include`s as
///   [`ImportEdge::module_only`] imports and their non-`static` file-scope names as exports; Rust,
///   C++, Kotlin, Dart and Elixir files resolve through vendored `locals` queries instead of
///   having no engine.
/// - 16: C# names lead on to their declared type, so `x.M()` on a local, field, property, parameter,
///   `foreach`, `catch` or pattern variable resolves through the members of the type (14 is the C
///   ruleset and 15 the Rust one).
/// - 23: Lua files record their `require` calls with a literal module name as imports, which the
///   module stitch resolves to the `.lua` or `init.lua` file under the `package.path` templates.
/// - 21: Starlark files resolve through `starlark_syntax` scopes (a loaded name binds to its `load()`
///   symbol, a function, comprehension or lambda local to its binding, and every top-level binding
///   not starting with `_`, tuple targets and loop variables included, is an export), so cached
///   Starlark facts are recomputed.
/// - 19: Protocol Buffers files resolve through `protox-parse` and the protoc scoping rules
///   (`code-intel-proto`): their declarations are exports and the references no declaration of the
///   file binds are [`UnboundRef`]s the import join binds across files.
/// - 29: a Python blob records the `[code_intel] python_resolver` it was computed under, and the
///   `hybrid` and `ty` modes (feature `code-intel-ty`) record the [`ResolveEngine::Ty`] and
///   [`ResolveEngine::TyStackgraph`] engines.
/// - 29: merge of the Rust stack-graph ruleset with the C, Lua, C# and Java epochs above (Rust is 15).
/// - 32: merge of the Solidity import resolution (20) with the Python resolver modes above.
/// - 18: PHP files resolve through mago's names tier: declarations are exports keyed by their
///   fully-qualified name, and every use of a name is an intra edge or an import of that name.
/// - 33: merge of the PHP mago resolution (18) with the Solidity and Python resolver epochs above.
/// - 17: Python files read their exports, imports and star re-exports from ruff's parser: names bound
///   under `if`, `try`, `for`, `while`, `with` and `match` at module level, tuple-unpack and `with`
///   targets and `type` aliases are exports, and `from m import *` is a star [`ReexportEdge`] the
///   cross-file join follows through barrel `__init__.py` files.
/// - 35: merge of the Python resolver modes with the external SCIP index ingest with the PHP, Solidity and rust-analyzer epochs above, so cached facts are
///   recomputed.
/// - 36: merge of the Protocol Buffers `protox-parse` resolution (33 on its branch) with the epochs above.
/// - 37: merge of the Starlark `starlark_syntax` resolution (21) with the epochs above.
/// - 38: merge of the GraphQL schema-root resolution (33 on its branch) with the epochs above.
/// - 28: with `php_resolver = "mago-typed"`, PHP methods are exports keyed `Class::method`, and
///   `$this->m()`, `new Foo()->m()`, `self::m()`, `static::m()` and `Foo::m()` bind to them.
/// - 39: merge of the PHP typed tier (28 on its branch) with the epochs above.
/// - 40: C++ files resolve through stack-graph rules instead of the `locals` query, and record their
///   quoted `#include`s as [`ImportEdge::module_only`] imports and their file-scope names as exports.
/// - 41: Kotlin files resolve through stack-graph rules instead of `locals`, and record their imports
///   and their non-`private` top-level names as exports.
/// - 42: merge of the Protocol Buffers resolver choice (35 on its branch: `[code_intel] proto_resolver` is part
///   of the cache key, and a `.proto` file that overruns its wall-clock budget degrades with
///   [`DegradedReason::Timeout`]) with the epochs above.
/// - 43: Lua files resolve through the EmmyLua analyzer when the build has `code-intel-lua`
///   (`[code_intel] lua_resolver`): locals, upvalues, parameters and in-file globals bind to their
///   declarations, and the blob records [`ResolveEngine::EmmyLua`].
/// - 44: Python exports come from ruff's semantic model: a name in `__all__` or imported with
///   `from m import y as y` is a named [`ReexportEdge`] the join follows, and `[code_intel]
///   python_resolver = "ruff"` writes intra-file edges from ruff's scopes and bindings.
/// - 32: Solidity files resolve through Slang's binding graph (`[code_intel] solidity_resolver`):
///   references bind to their definitions across scopes, inheritance and `using for`, and the file
///   records its top-level declarations as exports and its `import` directives as imports, so cached
///   Solidity facts are recomputed.
/// - 45: merge of the Slang Solidity binding graph (32 on its branch) with the epochs above.
/// - 46: Rust, C#, Kotlin, Scala, Ruby and Swift files no longer record an edge from a use to its own
///   import binding, which no stitch redirects to the imported definition, so cached facts are recomputed.
/// - 47: SCIP freshness exempts the names the indexer does not spell at uses, and a Lua file's engine
///   (`[code_intel] lua_resolver`) is part of its cache key.
/// - 48: Ruby files resolve through the `ruby-prism` resolver when the build has `code-intel-ruby`
///   (`[code_intel] ruby_resolver`): locals bind through prism's scope depth, constants by lexical
///   nesting, class, module and constant definitions are exports keyed by their fully qualified
///   name, and calls to methods of the same class or its mixins bind to them; the blob records
///   [`ResolveEngine::Prism`].
/// - 49: Java stack-graph rules no longer abort the build of a file with an array-suffixed parameter
///   (`String args[]`) or a marker annotation as an annotation argument, so such files gain facts.
/// - 50: Rust and Kotlin files keep the edges from a use to its own import binding apart from `intra`, in
///   `import_bound`, for the import join that redirects them to the imported definition.
/// - 51: C# files with a qualified namespace name of six to eight segments build their stack graph, so they gain facts.
/// - 52: C# files record the names their `using` aliases bind as imports, and keep the edges from a use to
///   an alias in `import_bound` for the import join.
/// - 53: Scala files record their `import a.b.C` names as imports and their top-level types as exports,
///   and keep the edges from a use to an import binding in `import_bound` for the import join.
/// - 54: C# files whose conditional compilation (`#if` in a switch section or a type-parameter list) the grammar
///   cannot parse build their stack graph with the conditional directives neutralised, so they gain facts.
/// - 55: Swift files record their `import struct Foo.Bar` names as imports and their top-level declarations as
///   exports, and keep the edges from a use to an import binding in `import_bound` for the import join; Scala files
///   bind the uses of an imported name too.
/// - 56: Starlark files record their calls (`helper()`, `paths.join()`), so a call of a `load()`ed name binds across
///   files; a Go method call through a struct-field chain is no longer graded `name_unique` at query time.
/// - 57: a Starlark call through a receiver (`result.update(d)`) is no longer graded `name_unique` against a lone
///   top-level definition of the name at query time.
/// - 58: Starlark loads of `@name//pkg:f.bzl` in the repository `name` itself bind to its own `pkg/f.bzl`, and a
///   member call of a struct (`s.member(...)`, `s = struct(member = fn)`) binds to `fn`, also through a loaded `s`.
/// - 59: C# and Java files of 40-130 KB that spent the stack-graph step or stitch-phase cap (and C# files whose
///   neutralised retry did, which were reported as syntax errors) build under per-language caps, so they gain facts.
/// - 60: a file whose stack-graph build failed records the specific cause (`step_cap`, `syntax_error`, `other`, ...)
///   in [`FileResolvedRefs::degraded_cause`], so a status read and the sweep can tell the failures apart.
/// - 61: Swift files that import a module whole (`import Foo`) record the module and the uses no definition binds, so a
///   use binds to the one top-level declaration of that name in the module's files.
/// - 63: a file whose stack-graph build failed also records one bounded line of detail (the budget counters or the
///   first syntax error) in [`FileResolvedRefs::degraded_detail`], which the degraded-resolution summary shows.
/// - 64: C# files that import a namespace whole (`using Ns;`) and Scala files with a wildcard import (`import a.b._`)
///   record the module and the uses no definition binds, so a use binds to the one top-level type of that name in the
///   module's files; a Scala selector group's `_` is a wildcard of its package.
/// - 65: Python files get 2.5 times the default stack-graph step and stitch-phase caps, so a 50 KB test module no
///   longer degrades on the step cap.
/// - 66: Kotlin files with a wildcard import (`import a.b.*`) and Rust files with a glob `use` (`use a::b::*;`)
///   record the module and the uses no definition binds, so a use binds to the one top-level declaration of that
///   name in the module's files.
/// - 67: oxc 0.164 changes the JS/TS parser and semantic analysis used to build module and binding facts.
///   Dart local bindings and Starlark imports follow the updated language-pack grammars.
pub const RESOLVE_EPOCH: u16 = 67;

/// The engine that produced a file's resolution facts.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResolveEngine {
    /// oxc scopes joined to imports and exports (JavaScript and TypeScript).
    Oxc,
    /// Stack graphs (Python and Java).
    Stackgraph,
    /// `starlark_syntax` scopes (Starlark).
    Starlark,
    /// `protox-parse` descriptors joined by protoc's scoping rules (Protocol Buffers).
    Protox,
    /// mago's names tier (PHP).
    Mago,
    /// ruff's semantic model (Python, `[code_intel] python_resolver = "ruff"`).
    Ruff,
    /// Slang's Solidity binding graph.
    Slang,
    /// tree-sitter `locals` scope binding.
    Locals,
    /// `apollo-compiler`'s parser (GraphQL), whose definitions the schema-root join binds across files.
    Apollo,
    /// ty resolves plain names (Python, `python_resolver = "ty"`, or `hybrid` after the stack-graph
    /// rules gave up on the file).
    Ty,
    /// ty resolves plain names and the stack-graph rules resolve attribute accesses (Python,
    /// `python_resolver = "hybrid"`).
    TyStackgraph,
    /// The EmmyLua analyzer (Lua).
    EmmyLua,
    /// The `ruby-prism` parser with basemind's own scope and constant resolver (Ruby).
    Prism,
    /// No engine produced facts for the file.
    None,
}

/// Why a file did not get the facts of its preferred engine.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DegradedReason {
    /// The per-file wall-clock budget ran out.
    Timeout,
    /// A node, step, path or size cap was reached.
    NodeCap,
    /// The source is not valid UTF-8.
    NonUtf8,
    /// The engine failed on the file.
    Error,
    /// The engine has no ruleset, grammar or recognised file type for the file.
    Unsupported,
    /// A component helper was killed for exceeding its memory budget (ADR-0063, #848).
    Memory,
    /// The component that would have produced the facts is missing or incompatible, so the
    /// built-in engine answered instead.
    Unavailable,
}

/// An engine giving up on a file: the [`DegradedReason`] and, when the engine can name one, the
/// specific cause behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GiveUp {
    /// The reason recorded for the file.
    pub reason: DegradedReason,
    /// The snake_case cause behind `reason`, when known.
    pub cause: Option<&'static str>,
    /// One bounded line saying how the engine gave up (the budget counters, the first syntax error),
    /// when known.
    pub detail: Option<String>,
}

impl From<DegradedReason> for GiveUp {
    fn from(reason: DegradedReason) -> Self {
        Self {
            reason,
            cause: None,
            detail: None,
        }
    }
}

impl DegradedReason {
    /// The snake_case name used in answers and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::NodeCap => "node_cap",
            Self::NonUtf8 => "non_utf8",
            Self::Error => "error",
            Self::Unsupported => "unsupported",
            Self::Memory => "memory",
            Self::Unavailable => "unavailable",
        }
    }
}

impl ResolveEngine {
    /// The snake_case name used in answers and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oxc => "oxc",
            Self::Stackgraph => "stackgraph",
            Self::Starlark => "starlark",
            Self::Protox => "protox",
            Self::Mago => "mago",
            Self::Ruff => "ruff",
            Self::Slang => "slang",
            Self::Locals => "locals",
            Self::Apollo => "apollo",
            Self::Ty => "ty",
            Self::TyStackgraph => "ty_stackgraph",
            Self::EmmyLua => "emmylua",
            Self::Prism => "prism",
            Self::None => "none",
        }
    }
}

/// A resolved intra-file reference edge: a use identifier binds to a definition in the SAME file.
/// Both endpoints are byte spans into the file. Cross-file edges are never stored here (see the
/// module docs) — they are derived into the index at scan time.
///
/// A resolver orders its `intra` list by use position with a stable sort, so the same source always
/// yields the same list while the edges of one use keep the order the resolver found them in (the
/// innermost binding first).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedEdge {
    pub use_start: u32,
    pub use_end: u32,
    pub def_start: u32,
    pub def_end: u32,
}

/// An import binding this file introduces: the local name, the module specifier it came from, and
/// the imported name in the source module (`None` for default / namespace). Feeds the cross-file
/// join's importer side.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportEdge {
    pub local: String,
    pub specifier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported: Option<String>,
    /// Type-only import (`import type`) — runtime-erased, so the join must not emit a runtime edge.
    #[serde(default)]
    pub is_type: bool,
    pub local_start: u32,
    /// An import that binds no name: a side-effect import (`import './x'`), a namespace import
    /// (`import * as ns from`) or a re-export (`export * from`, `export { x } from`). It is a file
    /// edge for the import graph and never joins an export; `local` is empty and `local_start` is the
    /// specifier's offset.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub module_only: bool,
}

/// A name this file exports. Feeds the cross-file join's target side.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportEdge {
    pub name: String,
    pub name_start: u32,
}

/// A re-export this file forwards from another module: `export { a as b } from './m'` (named) or
/// `export * from './m'` (star). Feeds the cross-file join's hops through barrel files: a name the
/// file does not define itself resolves through the module it forwards from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReexportEdge {
    /// Module specifier the forwarded names come from, e.g. `./impl`.
    pub specifier: String,
    /// Start byte of the module specifier.
    pub specifier_start: u32,
    /// The one name a named re-export forwards; `None` for `export * from`, which forwards every
    /// name of the source module except `default`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named: Option<NamedReexport>,
    /// Type-only re-export (`export type { T } from`, `export type * from`) — runtime-erased, so the
    /// join does not follow it.
    #[serde(default)]
    pub is_type: bool,
}

/// The names of a named re-export `export { imported as exported } from './m'`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NamedReexport {
    /// The name this file exports (`b`).
    pub exported: String,
    /// The name in the source module (`a`).
    pub imported: String,
}

impl ReexportEdge {
    /// The module request behind this re-export, as the `module_only` `ImportEdge` a
    /// `crate::intel::resolver::SpecifierResolver` resolves.
    pub fn module_request(&self) -> ImportEdge {
        ImportEdge {
            local: String::new(),
            specifier: self.specifier.clone(),
            imported: None,
            is_type: self.is_type,
            local_start: self.specifier_start,
            module_only: true,
        }
    }

    /// The name to look up in the source module when this re-export provides `wanted`, or `None`
    /// when it does not forward `wanted`.
    pub fn forwards<'a>(&'a self, wanted: &'a str) -> Option<&'a str> {
        match &self.named {
            Some(named) => (named.exported == wanted).then_some(named.imported.as_str()),
            None => (wanted != "default").then_some(wanted),
        }
    }
}

/// A reference the per-file pass left unbound: a qualified name path and the span of its last
/// segment. A join over several files binds it to an export of another file (the `.tf` files of one
/// Terraform module directory today; Go packages and Bash `source` next), so the per-file pass
/// stays a function of one file's bytes while the join supplies what the file cannot see.
///
/// `path` is the language's own spelling of the name: `["var", "x"]`, `["module", "m", "o"]`, or a
/// bare `["Foo"]`. An [`ExportEdge`] of the same language names its declaration by the segments of
/// `path` joined with `.`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnboundRef {
    pub path: Vec<String>,
    /// Byte span of the last segment of `path`: the use site an edge to the binding is keyed on.
    pub start: u32,
    pub end: u32,
}

impl UnboundRef {
    /// The `.`-joined name an [`ExportEdge`] of the declaration carries.
    pub fn qualified_name(&self) -> String {
        self.path.join(".")
    }
}

/// Per-file resolution facts — a pure function of the file's bytes, hence content-addressable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileResolvedRefs {
    pub schema_ver: u16,
    /// The [`RESOLVE_EPOCH`] the facts were computed under.
    #[serde(default)]
    pub resolve_epoch: u16,
    /// Stamp of the `.tsg` ruleset the facts were computed under, part of the cache key; `0` for a
    /// language without one and for blobs written before the field existed, which a stack-graph
    /// language reads as stale once.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ruleset: u32,
    pub language: String,
    /// Whether the facts came from the precise engines (`[code_intel] precise_resolution`); facts
    /// computed without them are not what a precise run should serve. Part of the cache key, see
    /// [`crate::intel::resolve_cache`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub precise: bool,
    /// The `[code_intel] python_resolver` a Python file was resolved under; the default for every
    /// other language. Part of the cache key.
    #[serde(default, skip_serializing_if = "is_default_python_resolver")]
    pub python_resolver: PythonResolver,
    /// The JS/TS source dialect (the lower-cased file extension, which picks module/script and JSX
    /// parsing); empty for every other language. Part of the cache key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dialect: String,
    /// The engine that produced these facts; absent on blobs written before epoch 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<ResolveEngine>,
    /// Why the preferred engine did not produce these facts; absent when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<DegradedReason>,
    /// The specific cause behind [`Self::degraded_reason`] when the engine reports one (a stack-graph
    /// build's `step_cap`, `syntax_error`, `other`, ...); absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_cause: Option<String>,
    /// One bounded line behind [`Self::degraded_cause`]: the budget counters a spent cap left, or
    /// the first syntax error; absent when the engine gave none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_detail: Option<String>,
    /// Intra-file resolved reference edges (use span → in-file definition span).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub intra: Vec<ResolvedEdge>,
    /// Edges from a use to one of this file's own import bindings, for the languages whose import
    /// join redirects them across files (Rust, Kotlin). They stay out of `intra`, where an edge to a
    /// binding no join redirects would read as a definition in the importing file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub import_bound: Vec<ResolvedEdge>,
    /// Import bindings this file introduces (cross-file join source side).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<ImportEdge>,
    /// Names this file exports (cross-file join target side).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exports: Vec<ExportEdge>,
    /// Names this file re-exports from other modules (cross-file join hops).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reexports: Vec<ReexportEdge>,
    /// References the engine could not bind inside this file, for the joins that read several files
    /// (cross-file join source side). Bounded per file; a file that hit the bound records
    /// [`DegradedReason::NodeCap`] and holds the references seen before it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unbound: Vec<UnboundRef>,
    /// The name in a Go file's `package` clause; empty for every other language. Files of one
    /// directory with the same name are one package, which the package join reads.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub package: String,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

fn is_default_python_resolver(value: &PythonResolver) -> bool {
    *value == PythonResolver::default()
}

impl FileResolvedRefs {
    /// A resolution record carrying the current schema version and language, ready to fill.
    pub fn new(language: impl Into<String>) -> Self {
        Self {
            schema_ver: SCHEMA_VER,
            resolve_epoch: RESOLVE_EPOCH,
            ruleset: 0,
            language: language.into(),
            precise: false,
            python_resolver: PythonResolver::default(),
            dialect: String::new(),
            engine: None,
            degraded_reason: None,
            degraded_cause: None,
            degraded_detail: None,
            intra: Vec::new(),
            import_bound: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
            reexports: Vec::new(),
            unbound: Vec::new(),
            package: String::new(),
        }
    }

    /// True when this file yielded no resolution facts at all — the second pass writes no index
    /// entries for it.
    pub fn is_empty(&self) -> bool {
        self.intra.is_empty()
            && self.import_bound.is_empty()
            && self.imports.is_empty()
            && self.exports.is_empty()
            && self.reexports.is_empty()
            && self.unbound.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reexport(named: Option<(&str, &str)>) -> ReexportEdge {
        ReexportEdge {
            specifier: "./impl".to_string(),
            specifier_start: 7,
            named: named.map(|(exported, imported)| NamedReexport {
                exported: exported.to_string(),
                imported: imported.to_string(),
            }),
            is_type: false,
        }
    }

    #[test]
    fn a_named_reexport_forwards_only_its_exported_name_under_the_source_name() {
        let renamed = reexport(Some(("tool", "helper")));
        assert_eq!(renamed.forwards("tool"), Some("helper"));
        assert_eq!(renamed.forwards("helper"), None);
    }

    #[test]
    fn a_star_reexport_forwards_every_name_but_default() {
        let star = reexport(None);
        assert_eq!(star.forwards("helper"), Some("helper"));
        assert_eq!(star.forwards("default"), None);
    }

    #[test]
    fn the_module_request_is_a_module_only_import_of_the_specifier() {
        assert_eq!(
            reexport(None).module_request(),
            ImportEdge {
                local: String::new(),
                specifier: "./impl".to_string(),
                imported: None,
                is_type: false,
                local_start: 7,
                module_only: true,
            }
        );
    }

    #[test]
    fn the_ty_engines_have_stable_names() {
        assert_eq!(ResolveEngine::Ty.as_str(), "ty");
        assert_eq!(ResolveEngine::TyStackgraph.as_str(), "ty_stackgraph");
    }

    #[test]
    fn the_default_python_resolver_stamp_is_not_serialized_and_another_round_trips() {
        let mut refs = FileResolvedRefs::new("python");
        let default_bytes = rmp_serde::to_vec_named(&refs).expect("encode");
        assert!(
            !default_bytes.windows(15).any(|w| w == b"python_resolver"),
            "a blob under the default mode is byte-identical to one written before the stamp existed"
        );
        refs.python_resolver = PythonResolver::Hybrid;
        let bytes = rmp_serde::to_vec_named(&refs).expect("encode");
        let back: FileResolvedRefs = rmp_serde::from_slice(&bytes).expect("decode");
        assert_eq!(back.python_resolver, PythonResolver::Hybrid);
    }
}
