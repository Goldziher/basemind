//! Solidity reference resolution with Slang's binding graph (feature `code-intel-solidity`).
//!
//! Slang is a Solidity compiler front end: a parser per language version and a binding graph that
//! binds each identifier to its definition through scopes, inheritance, `super`, `using for` and
//! member access. [`resolve_solidity`] turns one file into [`FileResolvedRefs`]:
//!
//! - the language version is the latest one the file's `pragma solidity` admits (the latest Slang
//!   supports when the file has none), because a grammar of the wrong version rejects valid code;
//! - the file is a compilation unit of its own, with every `import` left unresolved, so the binding
//!   graph answers for names the file declares and inherits from itself, and the result stays a
//!   pure function of the file's bytes, which the resolve cache needs;
//! - `intra` holds each reference bound to a definition of the file, `exports` the file's top-level
//!   declarations and `imports` its `import` directives, which a join over several files reads.
//!
//! A file Slang cannot take (not UTF-8, over the size cap, no version its pragma admits, a parse
//! error) is an `Err(DegradedReason)`, and the dispatcher resolves it with tree-sitter instead.

use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slang_solidity::bindings::BindingLocation;
use slang_solidity::compilation::{CompilationBuilder, CompilationBuilderConfig, CompilationUnit};
use slang_solidity::cst::{Cursor, EdgeLabel, NonterminalKind, TerminalKind, TextRange};
use slang_solidity::utils::LanguageFacts;

use crate::config::SolidityResolver;
use crate::intel::model::{DegradedReason, ExportEdge, FileResolvedRefs, ImportEdge, ResolveEngine, ResolvedEdge};
use crate::lang::LangId;

/// The id of the one file of a compilation unit.
const FILE_ID: &str = "input.sol";

/// Sources above this size are left to tree-sitter: the binding graph of a file grows with it.
const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;

/// Wall-clock budget of one file. Slang cannot be interrupted mid-parse, so the clock is checked
/// after the binding graph is built and at every reference of the walk; a file that overruns
/// degrades with [`DegradedReason::Timeout`] and tree-sitter answers instead.
const RESOLVE_BUDGET: Duration = Duration::from_secs(5);

/// Most identifiers one file's walk visits before it degrades with [`DegradedReason::NodeCap`].
const MAX_REFERENCES: usize = 500_000;

/// The cache stamp of a file resolved by Slang; a file resolved by tree-sitter carries `0`. Bump it
/// with the exact `slang_solidity` version pinned in `Cargo.toml`.
const ENGINE_STAMP: u32 = 1;

/// The terminals an `import` path is written as.
const PATH_LITERALS: [TerminalKind; 2] = [
    TerminalKind::DoubleQuotedStringLiteral,
    TerminalKind::SingleQuotedStringLiteral,
];

/// The top-level declarations a Solidity file exports.
const DECLARATIONS: [NonterminalKind; 10] = [
    NonterminalKind::ContractDefinition,
    NonterminalKind::InterfaceDefinition,
    NonterminalKind::LibraryDefinition,
    NonterminalKind::StructDefinition,
    NonterminalKind::EnumDefinition,
    NonterminalKind::EventDefinition,
    NonterminalKind::ErrorDefinition,
    NonterminalKind::FunctionDefinition,
    NonterminalKind::ConstantDefinition,
    NonterminalKind::UserDefinedValueTypeDefinition,
];

static SLANG_SELECTED: AtomicBool = AtomicBool::new(true);

/// Select the Solidity engine from `[code_intel] solidity_resolver`. Call before a scan resolves
/// files; the choice is part of the resolve cache key, so changing it recomputes Solidity files.
pub(crate) fn configure(resolver: SolidityResolver) {
    SLANG_SELECTED.store(resolver == SolidityResolver::Slang, Ordering::Relaxed);
}

/// Whether Solidity files resolve through Slang.
pub(crate) fn selected() -> bool {
    SLANG_SELECTED.load(Ordering::Relaxed)
}

/// The resolve cache stamp of `resolver`: nonzero for Slang, `0` for tree-sitter.
pub(crate) fn engine_stamp(resolver: SolidityResolver) -> u32 {
    if resolver == SolidityResolver::Slang {
        ENGINE_STAMP
    } else {
        0
    }
}

/// The resolve cache stamp of the Solidity engine in use.
pub(crate) fn stamp() -> u32 {
    let resolver = if selected() {
        SolidityResolver::Slang
    } else {
        SolidityResolver::TreeSitter
    };
    engine_stamp(resolver)
}

/// A compilation unit of one file whose imports stay unresolved.
struct SingleFile<'a> {
    source: &'a str,
}

impl CompilationBuilderConfig for SingleFile<'_> {
    type Error = Infallible;

    fn read_file(&mut self, file_id: &str) -> Result<Option<String>, Infallible> {
        Ok((file_id == FILE_ID).then(|| self.source.to_string()))
    }

    fn resolve_import(
        &mut self,
        _source_file_id: &str,
        _import_path_cursor: &Cursor,
    ) -> Result<Option<String>, Infallible> {
        Ok(None)
    }
}

/// A terminal's text and byte span.
struct Token {
    text: String,
    start: u32,
}

/// Resolve one Solidity file with Slang.
///
/// Fails with the reason the file is left to tree-sitter: [`DegradedReason::NonUtf8`],
/// [`DegradedReason::NodeCap`] over [`MAX_SOURCE_BYTES`], [`DegradedReason::Unsupported`] when no
/// version Slang supports satisfies the file's `pragma solidity`, and [`DegradedReason::Error`]
/// when the file does not parse under the version its pragma selects. A file that overruns
/// [`RESOLVE_BUDGET`] fails with [`DegradedReason::Timeout`], and one with over [`MAX_REFERENCES`]
/// identifiers with [`DegradedReason::NodeCap`].
pub(crate) fn resolve_solidity(lang: LangId, source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    resolve_within(lang, source, RESOLVE_BUDGET)
}

/// [`resolve_solidity`] under a wall-clock `budget`.
fn resolve_within(lang: LangId, source: &[u8], budget: Duration) -> Result<FileResolvedRefs, DegradedReason> {
    let started = Instant::now();
    let text = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if text.len() > MAX_SOURCE_BYTES {
        return Err(DegradedReason::NodeCap);
    }
    let version = LanguageFacts::infer_language_versions(text)
        .last()
        .cloned()
        .ok_or(DegradedReason::Unsupported)?;
    let mut builder =
        CompilationBuilder::create(version, SingleFile { source: text }).map_err(|_| DegradedReason::Error)?;
    builder.add_file(FILE_ID).map_err(|_| DegradedReason::Error)?;
    let unit = builder.build();
    let file = unit.file(FILE_ID).ok_or(DegradedReason::Error)?;
    if !file.errors().is_empty() {
        return Err(DegradedReason::Error);
    }
    if started.elapsed() >= budget {
        return Err(DegradedReason::Timeout);
    }
    let root = file.create_tree_cursor();
    let mut out = FileResolvedRefs::new(lang);
    out.intra = intra_edges(&unit, &root, started, budget)?;
    out.imports = imports(&root);
    out.exports = exports(&root);
    out.engine = Some(ResolveEngine::Slang);
    Ok(out)
}

/// Every identifier the binding graph binds to a definition of the file, one edge per definition,
/// ordered by use position.
///
/// Fails with [`DegradedReason::Timeout`] once `budget` has elapsed since `started` and with
/// [`DegradedReason::NodeCap`] past [`MAX_REFERENCES`] identifiers.
fn intra_edges(
    unit: &CompilationUnit,
    root: &Cursor,
    started: Instant,
    budget: Duration,
) -> Result<Vec<ResolvedEdge>, DegradedReason> {
    let graph = unit.binding_graph();
    let mut cursor = root.spawn();
    let mut edges = Vec::new();
    let mut visited = 0usize;
    while cursor.go_to_next_terminal_with_kind(TerminalKind::Identifier) {
        visited += 1;
        if visited > MAX_REFERENCES {
            return Err(DegradedReason::NodeCap);
        }
        if started.elapsed() >= budget {
            return Err(DegradedReason::Timeout);
        }
        let Some(reference) = graph.reference_at(&cursor) else {
            continue;
        };
        let Some((use_start, use_end)) = span(&cursor.text_range()) else {
            continue;
        };
        for definition in reference.definitions() {
            let BindingLocation::UserFile(location) = definition.name_location() else {
                continue;
            };
            let Some((def_start, def_end)) = span(&location.cursor().text_range()) else {
                continue;
            };
            edges.push(ResolvedEdge {
                use_start,
                use_end,
                def_start,
                def_end,
            });
        }
    }
    edges.sort_by_key(|edge| edge.use_start);
    Ok(edges)
}

/// The `import` directives of the file. `import "p"`, `import "p" as N` and `import * as N from "p"`
/// bind no single name and are module-only; `import {A, B as C} from "p"` binds each symbol.
fn imports(root: &Cursor) -> Vec<ImportEdge> {
    let mut directives = root.spawn();
    let mut out = Vec::new();
    while directives.go_to_next_nonterminal_with_kind(NonterminalKind::ImportDirective) {
        out.extend(directive_imports(&directives));
    }
    out
}

fn directive_imports(directive: &Cursor) -> Vec<ImportEdge> {
    let Some(path) = tokens(directive, &PATH_LITERALS).into_iter().next() else {
        return Vec::new();
    };
    let specifier = path.text.trim().trim_matches(['"', '\'']).to_string();
    let mut symbols = directive.spawn();
    let mut named = Vec::new();
    while symbols.go_to_next_nonterminal_with_kind(NonterminalKind::ImportDeconstructionSymbol) {
        let names = tokens(&symbols, &[TerminalKind::Identifier]);
        let Some(imported) = names.first() else {
            continue;
        };
        let local = names.last().unwrap_or(imported);
        named.push(ImportEdge {
            local: local.text.clone(),
            specifier: specifier.clone(),
            imported: Some(imported.text.clone()),
            is_type: false,
            local_start: local.start,
            module_only: false,
        });
    }
    if !named.is_empty() {
        return named;
    }
    vec![ImportEdge {
        local: String::new(),
        specifier,
        imported: None,
        is_type: false,
        local_start: path.start,
        module_only: true,
    }]
}

/// The names the file declares at its top level, each at its declaring identifier.
fn exports(root: &Cursor) -> Vec<ExportEdge> {
    let mut members = root.spawn();
    let mut out = Vec::new();
    while members.go_to_next_nonterminal_with_kind(NonterminalKind::SourceUnitMember) {
        let mut declaration = members.spawn();
        if !declaration.go_to_next_nonterminal_with_kinds(&DECLARATIONS) {
            continue;
        }
        if let Some(name) = declared_name(&declaration) {
            out.push(ExportEdge {
                name: name.text,
                name_start: name.start,
            });
        }
    }
    out
}

/// The identifier a declaration is named by: the `name` child, which is an identifier itself or a
/// function name wrapping one. A function with no identifier (`fallback`, `receive`) has none.
fn declared_name(declaration: &Cursor) -> Option<Token> {
    let mut child = declaration.spawn();
    if !child.go_to_first_child() {
        return None;
    }
    while child.label() != EdgeLabel::Name {
        if !child.go_to_next_sibling() {
            return None;
        }
    }
    if child.node().is_terminal_with_kind(TerminalKind::Identifier) {
        return token_at(&child);
    }
    tokens(&child, &[TerminalKind::Identifier]).into_iter().next()
}

/// The terminals of `kinds` below `root`, in source order.
fn tokens(root: &Cursor, kinds: &[TerminalKind]) -> Vec<Token> {
    let mut cursor = root.spawn();
    let mut found = Vec::new();
    while cursor.go_to_next_terminal_with_kinds(kinds) {
        found.extend(token_at(&cursor));
    }
    found
}

fn token_at(cursor: &Cursor) -> Option<Token> {
    let (start, _) = span(&cursor.text_range())?;
    Some(Token {
        text: cursor.node().unparse(),
        start,
    })
}

/// A node's byte span, `None` for one beyond what a `u32` offset holds.
fn span(range: &TextRange) -> Option<(u32, u32)> {
    Some((
        u32::try_from(range.start.utf8).ok()?,
        u32::try_from(range.end.utf8).ok()?,
    ))
}

#[cfg(test)]
#[path = "slang_tests.rs"]
mod tests;
