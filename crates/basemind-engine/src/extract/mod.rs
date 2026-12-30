#[cfg(test)]
mod c_family_parity_tests;
#[cfg(test)]
mod call_position_tests;
#[cfg(test)]
mod call_site_tests;
#[cfg(test)]
mod const_signature_tests;
#[cfg(test)]
mod csharp_parity_tests;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub mod doc;
pub(crate) mod doc_component;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub mod doc_cost;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub mod doc_fallback;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub mod doc_guard;
pub(crate) mod doc_ner;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub mod doc_pool;
pub mod doc_record;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub(crate) mod doc_sandbox;
#[cfg(feature = "documents")]
#[allow(
    dead_code,
    reason = "each platform builds its sandbox from one half of these filters; tests cover both"
)]
mod doc_sandbox_filters;
#[cfg(all(feature = "documents", feature = "intelligence", target_os = "linux"))]
mod doc_sandbox_linux;
#[cfg(all(feature = "documents", feature = "intelligence", target_os = "macos"))]
mod doc_sandbox_macos;
#[cfg(feature = "documents")]
#[allow(dead_code, reason = "the path queries are the policy table's test surface")]
pub(crate) mod doc_sandbox_policy;
#[cfg(all(feature = "documents", feature = "intelligence", windows))]
mod doc_sandbox_windows;
pub mod doc_seam;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub(crate) mod doc_tessdata;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub mod doc_tiers;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub mod doc_worker;
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub(crate) mod doc_worker_limits;
#[cfg(all(feature = "documents", feature = "intelligence"))]
mod doc_xberg;
pub(crate) mod http;
#[cfg(test)]
mod infra_relations_tests;
#[cfg(test)]
mod java_modifier_tests;
#[cfg(test)]
mod java_parity_tests;
pub mod l1;
pub mod l2;
pub mod l3;
pub mod locals;
#[cfg(test)]
mod lua_override_tests;
mod metrics;
#[cfg(test)]
mod override_parity_tests;
mod query_walk;
mod rationale;
mod rust_macro_items;
#[cfg(test)]
mod solidity_tests;
#[cfg(feature = "sql-ast")]
pub(crate) mod sql_ast;
#[cfg(all(test, feature = "sql-ast"))]
mod sql_ast_tests;
mod sql_header;
#[cfg(test)]
mod sql_relations_tests;
mod sql_scope;
mod starlark_header;
pub mod symbol_id;
#[cfg(test)]
mod symbol_id_tests;
#[cfg(test)]
mod symbol_kinds_proto_tests;
#[cfg(test)]
mod symbol_kinds_script_tests;
#[cfg(test)]
mod symbol_kinds_tests;
#[cfg(test)]
mod symbol_metrics_tests;
#[cfg(test)]
mod symbol_test_marker_tests;
mod test_marker;
mod visibility;

use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tree_sitter::Query;

use crate::call_control::CallControl;
use crate::lang::{LangError, LangId, ParseOutcome, parse_bounded, parse_timeout, with_parser};

use l1::extract_l1_from_tree;
use l2::extract_l2_from_tree;

/// Look up the capture name for a given capture index in a compiled query.
///
/// Shared by L1 (combined pass in `l1.rs`) and L2 (calls/docs in `l2.rs`) so
/// the identical one-liner is not repeated in two files.
pub(crate) fn capture_name(q: &Query, index: u32) -> &str {
    q.capture_names()[index as usize]
}

/// Parse once with the default timeout and run both L1 and (optionally) L2 extraction against
/// the shared tree. Eliminates the duplicate parse that the scanner previously paid when
/// `eager_l2` was enabled — one `with_parser` call instead of two.
///
/// When `eager_l2` is `false` the function returns `(l1, None)` and pays only for the single
/// parse + L1 query walk. When `eager_l2` is `true` an L2 failure is non-fatal: the function
/// returns `(l1, None)` rather than propagating the error, matching the scanner's existing
/// tolerance for L2 failures. A timeout is the exception: it is returned, so the file is retried.
///
/// `source` need not be UTF-8: it is parsed as [`crate::source_text::as_text`], whose offsets are
/// those of `source`.
pub fn extract_l1_l2(
    lang: LangId,
    source: &[u8],
    eager_l2: bool,
) -> Result<(FileMapL1, Option<FileMapL2>), ExtractError> {
    extract_l1_l2_controlled(lang, source, eager_l2, None)?.ok_or(ExtractError::ParseFailure)
}

type FileMaps = (FileMapL1, Option<FileMapL2>);

/// `None` means the file's parse was stopped by the caller.
pub(crate) fn extract_l1_l2_controlled(
    lang: LangId,
    source: &[u8],
    eager_l2: bool,
    control: Option<&CallControl>,
) -> Result<Option<FileMaps>, ExtractError> {
    if control.is_some_and(CallControl::is_stopped) {
        return Ok(None);
    }
    let text = crate::source_text::as_text(source);
    let source = text.as_bytes();
    let timeout = parse_timeout();
    let ControlFlow::Continue(outcome) = with_parser(lang, |p| parse_bounded(p, source, timeout, control))? else {
        return Ok(None);
    };
    let tree = match outcome {
        ParseOutcome::Ok(t) => t,
        ParseOutcome::Failed => return Err(ExtractError::ParseFailure),
        ParseOutcome::TimedOut => return Err(ExtractError::ParseTimeout(timeout)),
    };
    let bodies = rust_macro_items::MacroBodies::collect(lang, tree.root_node(), source)?;
    let l1 = extract_l1_from_tree(lang, &tree, source, &bodies)?;
    let l2 = match eager_l2.then(|| extract_l2_from_tree(lang, &tree, source, &bodies)) {
        Some(Ok(l2)) => Some(l2),
        // A walk cut short by the timeout is retried on the next scan, as a timed-out parse is.
        Some(Err(timeout @ ExtractError::ParseTimeout(_))) => return Err(timeout),
        Some(Err(_)) | None => None,
    };
    Ok(Some((l1, l2)))
}

/// Bumped any time the FileMap layout changes in an incompatible way OR the on-disk
/// directory shape changes. Stored in every serialized FileMap. Mismatch on read =
/// auto-wipe + re-scan.
///
/// - v3: per-view index directories under `.basemind/views/`.
/// - v4: path keys in the index and msgpack store became `RelPath` (BString) — the wire
///   format is identical for ASCII/UTF-8 paths but non-UTF-8 paths now round-trip via a
///   discriminated `{"bytes": [u8...]}` object.
pub const SCHEMA_VER: u16 = crate::version::BLOB_FORMAT;

/// Extractor epoch: a finer-grained sibling of [`SCHEMA_VER`] for extraction-OUTPUT changes that keep
/// the serialized shape readable.
///
/// [`SCHEMA_VER`] tracks the release minor and a mismatch wipes every cache, which a patch release
/// must never trigger. When an extractor fix changes what a blob SHOULD hold without changing its
/// layout (the signature of a symbol now ends at the grammar's body field instead of embedding the
/// body), bump this instead. Content-addressed blobs are never rewritten on their own — the file is
/// "unchanged" — so the scanner compares this against the epoch stamped on the `FileEntry` (the
/// cheap mtime+size shortcut) and on the blob's [`FileMapL1::extract_epoch`] (blob reuse), and
/// re-extracts only files whose entry or blob predates it, under the same bounded scan pipeline.
/// Anything written before the field existed deserializes as epoch `0`.
///
/// History:
/// - 1: symbol `signature` stops at the grammar's body field (`extract::l1::header_text`).
/// - 2: Rust outlines gain bodiless trait methods, nested `fn` items, items inside item-position
///   macro bodies, and trait impls written with a path or generic trait.
/// - 3: the BM25 keyword postings split camelCase and PascalCase identifiers into their words.
/// - 4: HTTP routes become `Route` symbols and literal-URL client calls become call rows (ADR-0048);
///   Java gains its own query override.
/// - 5: a call is recorded at its callee name (`b` of `a\n    .b()` or `a::b()`), not at the start of
///   its call expression.
/// - 6: Rust trait impls for a reference, tuple, unit, array, slice, pointer or primitive self type
///   become implementations, named by the type as written (`&mut T`, `(IpAddr, u16)`).
/// - 7: TypeScript, TSX, JavaScript, Java, Python and Go outlines gain the declarations their queries
///   missed (abstract classes, class and interface members, `var`, CommonJS exports, Java enums,
///   records, annotation types, constructors and fields, Python annotated fields and `type` aliases,
///   Go type aliases and interface methods), and member-expression and generic bases become
///   implementations.
/// - 8: a constant's signature keeps its name (`const NAME = value`) and covers only that member;
///   Go `const` and `var` members each take their own span instead of the whole group's.
/// - 9: HCL and Terraform files gain an outline: resources, data sources, variables, outputs, locals,
///   modules, providers and the `terraform` block, plus Terragrunt `include`, `dependency` and
///   `inputs`.
/// - 10: SQL, shell and SCSS files gain an outline: SQL `CREATE` statements, shell functions and
///   top-level variables, SCSS variables, mixins, functions and placeholder selectors.
/// - 11: Protocol Buffers files gain an outline (package, messages, enums and values, services and rpcs,
///   oneofs, extends, file options) and `import` edges; Starlark files gain functions, top-level
///   variables, rule targets and `load()` imports.
/// - 12: Java `static final` fields are constants; items inside Rust item-position macro bodies
///   (`macro_rules!`-style `cfg_*! { .. }` wrappers) are symbols; Rust outer doc comments are
///   captured under the grammar's `line_outer_doc_comment` and `block_outer_doc_comment` kinds.
/// - 13: TypeScript and TSX `new` expressions and `super(..)` calls, TSX component elements, Java
///   `new` expressions and method references, and Go generic calls through an index expression are
///   call sites.
/// - 14: a symbol records its container, qualified name and full span (first attribute or decorator
///   to the end of the definition, with the end position).
/// - 15: a SQL object's qualified name keeps its schema (`public.users`).
/// - 16: a function, method, constructor or accessor records `{lines, params, max_nesting,
///   cyclomatic}`.
/// - 17: a symbol marked as a test (`#[test]`, `@Test`, `[Fact]`, a Python `test_*` function, a Go
///   `TestXxx`) records `is_test`.
/// - 18: Java files gain import rows (single-type, static and wildcard declarations).
/// - 19: C# has an override query: calls, `new` expressions, base-list implementations, `using`
///   imports, and struct, record, enum, enum member, delegate, constructor, property and field symbols.
/// - 20: C and C++ files gain `#define` macros, `#include` imports, call sites and (C++) base-class
///   implementations, and C++ namespaces, aliases, destructors and operators are symbols.
/// - 21: shell `source` and `.` with a literal path are imports and every simple command is a call
///   site; a Terraform or HCL `var.`, `local.`, `module.`, `data.` or resource-address reference is a
///   call site on the declaring block, and a module `source` with a relative path is an import.
/// - 22: symbol metrics read a table of node kinds per language (Go, Java, JavaScript, TypeScript,
///   C, C++, C#, Rust, Python and shell) instead of one shared table.
/// - 23: a SQL query, view or function body is a call site on each table it reads or writes, and
///   `ALTER`, `DROP` and `TRUNCATE` use the object they change; the callee is the schema-qualified
///   object reference (`a.users`), so two schemas' tables stay apart.
/// - 24: a SQL `WITH` binding is not a table use, and `DROP INDEX` keeps its schema.
/// - 25: a JavaScript or TypeScript function named as the callback of a `describe`, `it` or `test`
///   call (`it('adds', adds)`) records `is_test`.
/// - 26: a symbol records whether it is `exported`, and a definition nested in a function body is
///   kept as its container's child instead of dropped with the function's local bindings.
/// - 27: Kotlin, PHP, Ruby, Scala and Swift gain override queries: call sites, constructor
///   invocations, implementations and, where the grammar has one, imports.
/// - 28: a Kotlin file records its `package` header as the module symbol the namespace resolvers read.
/// - 29: a Java class records its `extends` superclass as an inheritance edge, as it does an `implements` entry.
/// - 30: a Java `implements` or interface `extends` list records a generic, a qualified and a generic
///   qualified interface as an inheritance edge, not only a bare name.
/// - 31: chunking and enrichment moved into the `documents` helper, so a blob written by the
///   previous pipeline is re-extracted instead of reused.
/// - 32: the resolver query set grew (GraphQL, proto, Starlark, Solidity and the PHP/Lua/Rust
///   additions), which changes what every build extracts; it also carries the SQL output the
///   `sql-ast` feature adds (dialect-normalized relation names, `CREATE INDEX ... ON`, triggers and
///   foreign keys). One bump for both, because the query change re-extracts a default build anyway,
///   so the feature no longer needs an epoch of its own.
/// - 33: Ruby calls include bare identifiers and constant references (a constant-receiver `new` reports
///   the class), `include A::B` is an implementation, and `attr_*`, `Struct.new`, `Data.define` and
///   `define_method` with a literal name are symbols.
/// - 34: Starlark calls are recorded so loaded names bind across files.
/// - 35: the language pack moved to 2.2.0, whose grammars can parse and capture differently.
/// - 36: the language pack moved to 2.3.0, so cached files use the updated grammars and queries.
pub const EXTRACT_EPOCH: u16 = 36;

#[derive(Debug, Error)]
pub enum ExtractError {
    #[error("tree-sitter parse failure")]
    ParseFailure,
    #[error("tree-sitter parse timed out (> {0:?}) — file likely pathological")]
    ParseTimeout(std::time::Duration),
    #[error(transparent)]
    Lang(#[from] LangError),
    /// Document-tier extraction failure (xberg). Only constructable when the
    /// `documents` feature is enabled.
    #[cfg(feature = "documents")]
    #[error("xberg extraction failed: {0}")]
    Document(String),
    /// Document extraction overran its wall-clock budget (`[documents] extraction_timeout_secs`) and
    /// was abandoned.
    #[cfg(feature = "documents")]
    #[error("document extraction exceeded its {0:?} budget and was abandoned")]
    DocTimeout(std::time::Duration),
    /// Document extraction was not started: the document-phase budget is spent or too many timed-out
    /// extraction threads are still running. Not a verdict on the file; it is retried on the next scan.
    #[error("document extraction deferred: {0}")]
    DocDeferred(String),
    /// The document extraction worker process failed (`[documents] isolate = "process"`): `reason` is
    /// `worker_crashed`, `worker_timeout`, `worker_protocol` or `worker_unavailable`. The file is
    /// reported failed and the pass continues with a fresh worker.
    #[cfg(feature = "documents")]
    #[error("document extraction worker failed ({reason}): {detail}")]
    DocWorker { reason: &'static str, detail: String },
    /// The document extraction worker was ended by one of its own resource limits
    /// (`[documents] worker_memory_mb` / `worker_cpu_secs`, issue #721). `limit` is `memory`, `cpu`
    /// or `resource` when the platform only reports that a job-object ceiling ended it. The file is
    /// reported failed and the scan continues with a fresh worker.
    #[cfg(feature = "documents")]
    #[error("document extraction worker exceeded its {limit} limit: {detail}")]
    DocWorkerLimit { limit: &'static str, detail: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileMapL1 {
    pub schema_ver: u16,
    pub language: String,
    pub size_bytes: u64,
    /// True when tree-sitter recovered from one or more syntax errors.
    /// The map still contains every symbol/import the parser was able to identify.
    pub had_errors: bool,
    pub error_count: u32,
    pub symbols: Vec<Symbol>,
    pub imports: Vec<Import>,
    /// Inheritance / interface-implementation relationships detected in this file.
    /// Populated from the `;; section: implementations` query in each language's
    /// `.scm` override (or from `@reference.implementation` captures in TSLP's
    /// `tags.scm` adapted by `adapt_tslp_tags`). `#[serde(default)]` keeps existing
    /// L1 blobs without this field deserializable — no `SCHEMA_VER` bump needed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implementations: Vec<Implementation>,
    /// Inline rationale markers (WHY/NOTE/TODO/FIXME/HACK/SAFETY) and decision-record
    /// citations classified from this file's comments (ADR-0009). Persisted in the L1 blob so
    /// the read-side graph build consumes them synchronously; `#[serde(default)]` keeps older
    /// blobs deserializable, so no `RELEASE_MINOR` bump is required — repos populate it on their
    /// next rescan (fully on the next minor-release cache wipe).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rationale: Vec<RationaleRecord>,
    /// The [`EXTRACT_EPOCH`] this map was extracted under; `0` for blobs written before the field
    /// existed. A reader that finds `extract_epoch < EXTRACT_EPOCH` re-extracts instead of reusing.
    #[serde(default)]
    pub extract_epoch: u16,
}

/// The class of an inline rationale marker (ADR-0009), classified by deterministic patterns over
/// comment text. New variants extend the tail; `snake_case` wire names are stable.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RationaleKind {
    /// An explicit rationale — `WHY:` / `Rationale:` — the design reason behind the code.
    Why,
    /// A `NOTE:` — a caveat or clarification worth surfacing.
    Note,
    /// A `TODO:` — deferred work.
    Todo,
    /// A `FIXME:` — a known defect to repair.
    Fixme,
    /// A `HACK:` / `XXX:` — a deliberate shortcut.
    Hack,
    /// A Rust `SAFETY:` invariant justifying an `unsafe` block.
    Safety,
}

/// A rationale note extracted from a comment span and promoted to a graph node (ADR-0009).
/// `start_byte` is the comment's offset; the read-side build attaches the note to the nearest
/// code symbol and resolves any `citations` (e.g. `ADR-0001`) to decision-record nodes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RationaleRecord {
    pub kind: RationaleKind,
    /// The note text with the marker stripped, trimmed and length-bounded.
    pub text: String,
    /// Byte offset of the comment carrying the note.
    pub start_byte: u32,
    /// Normalized decision-record citations found in the note, e.g. `ADR-0001`, `RFC-2119`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<String>,
}

/// A single inheritance or interface-implementation relationship found in a source file.
///
/// Examples by language:
/// - Rust: `impl Drawable for Circle` → `trait_name = "Drawable"`, `impl_type = "Circle"`
/// - Python: `class Circle(Drawable):` → `trait_name = "Drawable"`, `impl_type = "Circle"`
/// - TypeScript: `class Circle extends Shape` → `trait_name = "Shape"`, `impl_type = "Circle"`
/// - Java: `class Circle implements Drawable` → `trait_name = "Drawable"`, `impl_type = "Circle"`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Implementation {
    /// The parent / trait / interface name (e.g. `Drawable` in `impl Drawable for Circle`).
    pub trait_name: String,
    /// The implementing type / subclass name (e.g. `Circle`).
    pub impl_type: String,
    pub start_byte: u32,
    pub start_row: u32,
    pub start_col: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub start_byte: u32,
    pub end_byte: u32,
    pub start_row: u32,
    pub start_col: u32,
    pub signature: Option<String>,
    /// Decorator/annotation strings attached to the symbol — currently populated for Python
    /// (`@dataclass`, `@property`, …). Empty for languages that don't surface a decorator
    /// concept. Serde-default so old msgpack indices without this field still deserialize.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decorators: Vec<String>,
    /// Where the symbol sits: its container, qualified name and full span. Unset in a blob written
    /// before [`EXTRACT_EPOCH`] 14 and for symbols a query does not position (document headings).
    #[serde(default, skip_serializing_if = "SymbolScope::is_unset")]
    pub scope: SymbolScope,
}

/// The placement of a [`Symbol`] in its file, beyond the start `Symbol` itself records.
///
/// The span covers the whole definition including leading attributes and decorators (not doc
/// comments); rows and columns are 0-based, columns count UTF-8 bytes, and the end is exclusive.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SymbolScope {
    /// Index in [`FileMapL1::symbols`] of the nearest symbol whose range holds this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<u32>,
    /// The container chain and the name, joined by `::` for Rust and `.` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    pub span_start_row: u32,
    pub span_start_col: u32,
    pub end_row: u32,
    pub end_col: u32,
    /// The symbol is a test: marked by an attribute or annotation, or named as its language's test
    /// runner expects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_test: bool,
    /// Size and branching of a function-like symbol; `None` for any other symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<SymbolMetrics>,
    /// The definition is part of its file's public surface: `pub` in Rust, a name without a leading
    /// `_` in Python, `export` in JavaScript and TypeScript, a capitalised name in Go, `public` in
    /// Java and C#. A definition nested in a function body is never exported.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exported: bool,
}

/// Complexity of one function-like symbol, counted from node kinds in the outline walk.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SymbolMetrics {
    /// Rows the definition spans.
    pub lines: u32,
    /// Entries in its parameter list.
    pub params: u32,
    /// Deepest nesting of branches, loops, `match` and `try` in its body; an `else if` adds none.
    pub max_nesting: u32,
    /// One plus the branches, loops, cases, handlers, conditional expressions and short-circuit
    /// operators in its body, not counting a nested function.
    pub cyclomatic: u32,
}

impl SymbolScope {
    /// True for a scope no extractor filled: the serializer leaves it out.
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }

    /// True when the span was recorded: a definition always ends past column 0 of row 0.
    pub fn has_span(&self) -> bool {
        (self.end_row, self.end_col) != (0, 0)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Enum,
    Class,
    Interface,
    Trait,
    Type,
    Const,
    Module,
    Macro,
    /// Rust `impl` blocks. The captured name is the type the impl is for (e.g. `Foo` in
    /// `impl Foo { ... }`), trait impls show the trait + type concatenated by the query.
    Impl,
    /// TypeScript `namespace Foo {…}` and ambient `module "foo" {…}` declarations.
    Namespace,
    /// TypeScript / JavaScript class accessors — `get x() {…}` and `set x(v) {…}`.
    /// Surfaced as distinct kinds so callers can search for accessors specifically and so
    /// `outline` rendering can highlight the read/write split.
    Getter,
    Setter,
    Unknown,
    /// Struct / class field. Captured by TSLP `tags.scm` under `@definition.field` in many
    /// languages; surfaced so symbol search can target data members.
    Field,
    /// Local or top-level binding — `let`/`var`/`const` in JS, Python `x = …` at module scope,
    /// `var` in Go, etc. Anything outside the override set lands here when TSLP tags it.
    Variable,
    /// Enum case / variant. Distinct from the parent `Enum` so callers can disambiguate.
    EnumVariant,
    /// Constructor / `__init__` / Rust `Self::new`-style associated fn marked as constructor
    /// by the grammar. Useful for "find all constructors" navigation.
    Constructor,
    /// Decorator / annotation symbol (`@Component`, `@dataclass`, Java `@Override`). We already
    /// surface decorator *strings* on `Symbol.decorators`; this kind covers grammars whose
    /// `tags.scm` emits the decorator as a standalone definition.
    Decorator,
    /// Markdown / Obsidian heading (ATX `#`/`##`… or setext underline). The captured name is the
    /// heading text; the heading hierarchy is implicit in document (line) order. Lets `outline` and
    /// `search_symbols` navigate a notes vault by section, mirroring how source symbols work.
    Heading,
    /// An HTTP route a server framework registers (ADR-0048). The name is the method and the
    /// normalized path (`GET /users/:param`); the signature is the handler's name.
    Route,
}

/// The wire name of a symbol kind, as every tool reports it.
pub(crate) fn kind_to_str(k: SymbolKind) -> &'static str {
    match k {
        SymbolKind::Function => "function",
        SymbolKind::Method => "method",
        SymbolKind::Struct => "struct",
        SymbolKind::Enum => "enum",
        SymbolKind::Class => "class",
        SymbolKind::Interface => "interface",
        SymbolKind::Trait => "trait",
        SymbolKind::Type => "type",
        SymbolKind::Const => "const",
        SymbolKind::Module => "module",
        SymbolKind::Macro => "macro",
        SymbolKind::Impl => "impl",
        SymbolKind::Namespace => "namespace",
        SymbolKind::Getter => "getter",
        SymbolKind::Setter => "setter",
        SymbolKind::Field => "field",
        SymbolKind::Variable => "variable",
        SymbolKind::EnumVariant => "enum_variant",
        SymbolKind::Constructor => "constructor",
        SymbolKind::Decorator => "decorator",
        SymbolKind::Heading => "heading",
        SymbolKind::Route => "route",
        SymbolKind::Unknown => "unknown",
    }
}

impl SymbolKind {
    pub fn from_capture_suffix(suffix: &str) -> Self {
        match suffix {
            "function" => Self::Function,
            "method" => Self::Method,
            "struct" => Self::Struct,
            "enum" => Self::Enum,
            "class" => Self::Class,
            "interface" => Self::Interface,
            "trait" => Self::Trait,
            "type" => Self::Type,
            "const" | "constant" => Self::Const,
            "module" => Self::Module,
            "macro" => Self::Macro,
            "impl" => Self::Impl,
            "namespace" => Self::Namespace,
            "getter" => Self::Getter,
            "setter" => Self::Setter,
            "field" => Self::Field,
            "variable" | "var" => Self::Variable,
            "enum_variant" | "variant" => Self::EnumVariant,
            "constructor" => Self::Constructor,
            "decorator" => Self::Decorator,
            "heading" => Self::Heading,
            "route" => Self::Route,
            _ => Self::Unknown,
        }
    }

    /// Rank used to break ties when two query patterns capture the same `(start_byte, name)`
    /// pair — the higher-scoring kind wins (e.g. `function` beats `const` for `const foo = () => …`).
    /// Bump scores carefully; tests assert kinds directly.
    pub(crate) fn specificity(self) -> u8 {
        use SymbolKind::*;
        match self {
            Unknown => 0,
            Const | Variable | Field | Decorator => 1,
            Function | Method | Struct | Enum | Class | Interface | Trait | Type | Module | Macro | Impl
            | Namespace | Getter | Setter | EnumVariant | Constructor | Heading | Route => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Import {
    /// Best-effort module path / symbol; None when the language doesn't expose one cleanly.
    pub module: Option<String>,
    pub raw: String,
    pub start_byte: u32,
    pub end_byte: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileMapL2 {
    pub schema_ver: u16,
    pub language: String,
    pub calls: Vec<Call>,
    pub docs: Vec<DocComment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Call {
    pub callee: String,
    pub start_byte: u32,
    pub end_byte: u32,
    /// 0-based row. Older L2 blobs predating this field deserialize to 0 — readers should
    /// treat (0, 0) as "unknown" and fall back to byte offsets when precise location matters.
    #[serde(default)]
    pub start_row: u32,
    /// 0-based byte column.
    #[serde(default)]
    pub start_col: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DocComment {
    pub text: String,
    pub start_byte: u32,
    pub end_byte: u32,
}
