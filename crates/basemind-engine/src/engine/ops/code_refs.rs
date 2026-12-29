//! Body of `code_refs`: the usages of a name or a file. Each relation is a read of the index
//! (`crate::engine::refs`): call sites of a name, the callers of one definition, implementations,
//! importers (of a module name, or of a file through the import graph), the definition a reference
//! binds to, or the import cycles.

use super::{SEARCH_LIMIT_DEFAULT, search_limit};
use crate::engine::budget::{apply_budget, budget};
use crate::engine::call_control::CallControl;
use crate::engine::cursor::Cursor;
use crate::engine::error::EngineError;
use crate::engine::files::IndexedFiles;
use crate::engine::positions::utf16_column;
use crate::engine::refs::calls::{
    certified_refs_revision, index_for_code_refs, revision_unavailable, run_find_callers, run_find_references,
};
use crate::engine::refs::graph::{GraphPage, run_cycles, run_graph_importers};
use crate::engine::refs::impls::run_find_implementations;
use crate::engine::refs::intel::run_goto_definition;
use crate::engine::refs::matching::Matching;
use crate::engine::refs::routes::{Endpoint, run_route_definition};
use crate::engine::rev_source::ContentSource;
use crate::engine::stale::flag_listed;
use crate::engine::types::code::{Encoding, SymbolSpan};
use crate::engine::types::refs::{
    CodeRefsParams, CodeRefsResult, DefinitionLocation, DependentsResponse, FindCallersParams, FindCallersResponse,
    FindImplementationsParams, FindReferencesParams, GotoDefinitionParams, ImplementationHit, ReferenceHit,
    ResolutionFilter,
};
use crate::engine::workspace::Workspace;
use crate::extract::{FileMapL1, Symbol};
use crate::path::RelPath;

/// What `code_refs` lists about a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relation {
    Callers,
    Implementations,
    Importers,
    Definition,
    Cycles,
}

impl Relation {
    fn parse(raw: Option<&str>) -> Result<Self, EngineError> {
        match raw.unwrap_or("callers") {
            "callers" => Ok(Self::Callers),
            "implementations" => Ok(Self::Implementations),
            "importers" => Ok(Self::Importers),
            "definition" => Ok(Self::Definition),
            "cycles" => Ok(Self::Cycles),
            other => Err(EngineError::invalid_argument(format!(
                "`code_refs`: unknown relation `{}`; expected `callers`, `implementations`, \
                 `importers`, `definition` or `cycles`",
                crate::quote::excerpt(other)
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Callers => "callers",
            Self::Implementations => "implementations",
            Self::Importers => "importers",
            Self::Definition => "definition",
            Self::Cycles => "cycles",
        }
    }
}

/// The argument shapes `code_refs` accepts, quoted in every shape error.
const REFS_SHAPES: &str = "accepted shapes: {name} (call sites of a name), {name, path} (callers of the definition in \
     that file; add `line` when several there share the name), {name, relation:\"implementations\", path?, line?} (implementors, scoped to the pinned base's \
     language family), \
     {name, relation:\"importers\"} (files whose imports name it), {path, relation:\"importers\", depth?} (files \
     importing that file, `depth` hops deep), {name, relation:\"definition\", path, line} (the definition a \
     reference binds to), {relation:\"cycles\", path?} (import cycles, or the one holding that file); a \
     `METHOD /path` name is a route: its callers are the HTTP calls matching it, its `definition` the route an \
     HTTP call on `line` reaches";

impl Workspace {
    /// `code_refs`: usages of a name: call sites, implementations, importers, or the definition a
    /// reference binds to; or a file's importers and the import cycles.
    pub fn code_refs(&self, p: CodeRefsParams) -> Result<CodeRefsResult, EngineError> {
        self.code_refs_until(p, &CallControl::default())
    }

    /// [`Workspace::code_refs`] that stops with [`EngineError::Cancelled`] once `control` says so:
    /// before any index read, and again before the lookup the relation runs.
    pub fn code_refs_until(&self, p: CodeRefsParams, control: &CallControl) -> Result<CodeRefsResult, EngineError> {
        control.check()?;
        let revision = {
            let store = self.store_read();
            certified_refs_revision(&store)?.map(|revision| (revision.to_owned(), store.revision_snapshot))
        };
        let answer = code_refs(self, p, control)?;
        if let Some((revision, snapshot)) = revision {
            let store = self.store_read();
            if store.revision_snapshot != snapshot || certified_refs_revision(&store)? != Some(revision.as_str()) {
                return Err(revision_unavailable(&store));
            }
        }
        Ok(answer)
    }
}

/// Replace a `symbol_id` given as the `name` of relation `callers` by the definition's name and its
/// `path`/`line` pin. An id beside either is refused: it already pins. Relation `implementations`
/// refuses an id: the index lists implementations by trait name alone, which same-named traits
/// share, so it cannot narrow an id to one definition.
fn pin_symbol_id(ws: &Workspace, p: &mut CodeRefsParams, relation: Relation) -> Result<(), EngineError> {
    let Some(id) = p.name.as_deref().filter(|name| super::impact::is_symbol_id(name)) else {
        return Ok(());
    };
    if relation == Relation::Implementations {
        return Err(EngineError::invalid_argument(format!(
            "`code_refs`: relation `implementations` takes the trait's name, not a `symbol_id`; the index lists \
             implementations by trait name, which same-named traits share; {REFS_SHAPES}"
        )));
    }
    if p.path.is_some() || p.line.is_some() {
        return Err(EngineError::invalid_argument(format!(
            "`code_refs`: a `symbol_id` pins one definition; drop `path` and `line`; {REFS_SHAPES}"
        )));
    }
    let (name, pin) = super::impact::resolve_symbol_id(ws, "code_refs", id)?;
    p.name = Some(name);
    p.path = Some(pin.path);
    p.line = pin.line;
    Ok(())
}

fn code_refs(ws: &Workspace, mut p: CodeRefsParams, control: &CallControl) -> Result<CodeRefsResult, EngineError> {
    let relation = Relation::parse(p.relation.as_deref())?;
    if matches!(relation, Relation::Callers | Relation::Implementations) {
        pin_symbol_id(ws, &mut p, relation)?;
    }
    let encoding = p.encoding;
    let substring = Matching::parse(p.match_mode.as_deref())? == Matching::Substring;
    let shape_error = |problem: &str| EngineError::invalid_argument(format!("`code_refs`: {problem}; {REFS_SHAPES}"));
    if relation != Relation::Definition && p.column.is_some() {
        return Err(shape_error("`column` applies only to relation `definition`"));
    }
    if p.depth.is_some() && !(relation == Relation::Importers && p.path.is_some()) {
        return Err(shape_error("`depth` applies only to relation `importers` with `path`"));
    }
    if p.line.is_some() && (matches!(relation, Relation::Importers | Relation::Cycles) || p.path.is_none()) {
        return Err(shape_error(
            "`line` needs `path`: it picks one of several same-named definitions, or locates the reference \
             for relation `definition`",
        ));
    }
    if relation != Relation::Callers && p.resolution.is_some() {
        return Err(shape_error(
            "`resolution` filters call sites and applies only to relation `callers`",
        ));
    }
    if relation != Relation::Callers && p.changed.is_some() {
        return Err(shape_error("`changed` applies to call sites, relation `callers`, only"));
    }
    let resolution = p
        .resolution
        .as_deref()
        .map(ResolutionFilter::parse)
        .transpose()
        .map_err(|problem| EngineError::invalid_argument(format!("`code_refs`: {problem}")))?;
    let page = |p: &CodeRefsParams| GraphPage {
        limit: p.limit,
        cursor: p.cursor.clone(),
        max_tokens: budget(p.max_tokens),
    };
    control.check()?;
    match (relation, &p.path) {
        (Relation::Cycles, path) => {
            if p.name.is_some() || p.match_mode.is_some() {
                return Err(shape_error(
                    "relation `cycles` takes no `name` or `match`; `path` narrows it to one file's cycle",
                ));
            }
            return run_cycles(ws, path.as_ref(), page(&p)).map(CodeRefsResult::Cycles);
        }
        (Relation::Importers, Some(path)) => {
            if p.name.is_some() || p.match_mode.is_some() {
                return Err(shape_error(
                    "relation `importers` takes `name` (matched against import text) or `path` (a file, \
                     through the import graph), not both, and no `match`",
                ));
            }
            return run_graph_importers(ws, path, p.depth, page(&p)).map(CodeRefsResult::GraphImporters);
        }
        _ => {}
    }
    let Some(name) = p.name else {
        return Err(shape_error(&format!("relation `{}` needs `name`", relation.as_str())));
    };
    control.check()?;
    let mut answer = match relation {
        Relation::Callers => {
            // Resolved before the map cache or the store lock is taken: `+importers` builds the
            // import graph under the store read lock.
            let scope = crate::engine::changed::resolve(ws, "code_refs", p.changed.as_deref())?;
            let scope_files = scope.as_ref().map(|scope| scope.len());
            let importers_unknown = scope
                .as_ref()
                .map(|scope| scope.importers_unknown().to_vec())
                .unwrap_or_default();
            let call_sites = CallSites {
                name,
                path: p.path,
                line: p.line,
                substring,
                limit: p.limit,
                cursor: p.cursor,
                max_tokens: budget(p.max_tokens),
                resolution,
                scope,
            };
            run_call_sites(ws, call_sites, scope_files, importers_unknown)
        }
        Relation::Implementations => {
            // A pinned base scopes the answer to its language family, so a Java interface does not
            // collect a TypeScript class that spells the same name.
            let pinned_family = match &p.path {
                Some(path) => Some(pinned_implementation_family(ws, path, &name, p.line)?),
                None => None,
            };
            ws.wait_map_ready();
            let idx = index_for_code_refs(&ws.store_read())?;
            let cache = ws.cache.load_full();
            run_find_implementations(
                &*idx,
                FindImplementationsParams {
                    trait_name: name,
                    substring,
                    language: None,
                    limit: p.limit,
                    max_tokens: budget(p.max_tokens),
                    cursor: p.cursor,
                },
                pinned_family.as_deref(),
                &cache,
                ws.token_estimate(),
                || ws.lifecycle_notice(),
            )
            .map(|mut implementations| {
                flag_listed(ws, &cache, &mut implementations.hits);
                implementations.resolution_note = ws.resolution_degraded().map(|summary| summary.note());
                CodeRefsResult::Implementations(implementations)
            })
        }
        Relation::Importers => {
            if p.match_mode.is_some() {
                return Err(shape_error(
                    "relation `importers` matches `name` against import paths and takes no `match`",
                ));
            }
            run_dependents(ws, name, p.limit, p.cursor, budget(p.max_tokens)).map(CodeRefsResult::Importers)
        }
        Relation::Definition => {
            let (Some(path), Some(line)) = (p.path, p.line) else {
                return Err(shape_error("relation `definition` needs `path` and `line`"));
            };
            if p.limit.is_some() || p.cursor.is_some() || p.max_tokens.is_some() || p.match_mode.is_some() {
                return Err(shape_error(
                    "relation `definition` returns one location and takes no `match`, `limit`, `cursor` or \
                     `max_tokens`",
                ));
            }
            if let Some(call) = Endpoint::parse(&name) {
                if p.column.is_some() {
                    return Err(shape_error(
                        "an HTTP call (`METHOD /path` name) is picked by `line` and `name`; drop `column`",
                    ));
                }
                run_route_definition(ws, path, line, &call).map(CodeRefsResult::Definition)
            } else {
                let column = match p.column {
                    Some(0) => return Err(shape_error("`column` is 1-based")),
                    Some(column) => Some(column - 1),
                    None => None,
                };
                let reference = GotoDefinitionParams {
                    path,
                    line,
                    column,
                    name,
                };
                run_goto_definition(ws, reference).map(CodeRefsResult::Definition)
            }
        }
        Relation::Cycles => unreachable!("answered above"),
    }?;
    finish_answer(ws, encoding, &mut answer)?;
    Ok(answer)
}

/// The arguments of relation `callers`: the call sites of a name, or with `path` the callers of the
/// definition there.
struct CallSites {
    name: String,
    path: Option<crate::path::RelPath>,
    line: Option<u32>,
    substring: bool,
    limit: Option<u32>,
    cursor: Option<Cursor>,
    max_tokens: Option<u32>,
    resolution: Option<ResolutionFilter>,
    scope: Option<crate::engine::scope::ChangeScope>,
}

/// Relation `callers`, with the `changed` scope's size.
fn run_call_sites(
    ws: &Workspace,
    p: CallSites,
    scope_files: Option<usize>,
    importers_unknown: Vec<String>,
) -> Result<CodeRefsResult, EngineError> {
    let mut answer = match p.path {
        Some(path) => {
            let callers = FindCallersParams {
                path,
                name: p.name,
                substring: p.substring,
                kind: None,
                line: p.line,
                limit: p.limit,
                max_tokens: p.max_tokens,
                cursor: p.cursor,
                resolution: p.resolution,
                scope: p.scope,
            };
            CodeRefsResult::Callers(run_callers(ws, callers)?)
        }
        None => {
            ws.wait_map_ready();
            let content = ContentSource::of(ws, "code_refs")?;
            let idx = index_for_code_refs(&ws.store_read())?;
            let cache = ws.cache.load_full();
            let references = run_find_references(
                &*idx,
                IndexedFiles::of(ws).at_content(content.as_ref()),
                &cache,
                FindReferencesParams {
                    name: p.name,
                    substring: p.substring,
                    limit: p.limit,
                    max_tokens: p.max_tokens,
                    cursor: p.cursor,
                    resolution: p.resolution,
                    scope: p.scope,
                },
                || ws.lifecycle_notice(),
                |hits| flag_listed(ws, &cache, hits),
            )?;
            CodeRefsResult::References(references)
        }
    };
    match &mut answer {
        CodeRefsResult::Callers(callers) => {
            callers.scope_files = scope_files;
            callers.scope_importers_unknown = importers_unknown;
        }
        CodeRefsResult::References(references) => {
            references.scope_files = scope_files;
            references.scope_importers_unknown = importers_unknown;
        }
        _ => unreachable!("relation `callers` answers call sites"),
    }
    Ok(answer)
}

/// Fill `symbol_id`, `qualified_name` and `span` on the rows that name a definition, then write every
/// column the answer carries in `encoding`'s unit.
fn finish_answer(ws: &Workspace, encoding: Encoding, answer: &mut CodeRefsResult) -> Result<(), EngineError> {
    enrich_rows(ws, answer);
    if encoding != Encoding::Utf8 {
        let revision_view = ws.store_read().view().starts_with("rev-");
        let content = if revision_view {
            ContentSource::of(ws, "code_refs")?
        } else {
            None
        };
        encode_columns(ws, content.as_ref(), answer);
    }
    Ok(())
}

/// Add the stable identity to the definition rows that were resolved from a byte offset: the
/// `definition` a reference binds to, and the implementation declarations of a trait.
fn enrich_rows(ws: &Workspace, answer: &mut CodeRefsResult) {
    match answer {
        CodeRefsResult::Definition(response) => {
            if let Some(location) = response.definition.as_mut() {
                enrich_location(ws, location);
            }
            for location in &mut response.ambiguous {
                enrich_location(ws, location);
            }
        }
        CodeRefsResult::Implementations(response) => {
            for hit in &mut response.hits {
                enrich_implementation(ws, hit);
            }
        }
        _ => {}
    }
}

/// The language family of the base `name` that `path` (and `line`, when given) pins, or an error
/// when the file is not indexed or holds no definition of that name. Implementations cannot be
/// listed for a base the caller named and the file does not define.
fn pinned_implementation_family(
    ws: &Workspace,
    path: &RelPath,
    name: &str,
    line: Option<u32>,
) -> Result<String, EngineError> {
    let store = ws.store_read();
    let cache = ws.cache.load_full();
    let files = IndexedFiles::of(ws);
    let (entry, l1) = crate::engine::freshness::indexed_outline(&store, &cache, path)
        .ok_or_else(|| crate::engine::files::not_indexed_in(&store, files.root, "code_refs", path))?;
    crate::engine::pick::pick_symbol("code_refs", path, None, &l1.symbols, None, name, None, line)?;
    Ok(crate::engine::refs::callers_page::language_family(&entry.language).to_string())
}

/// The outline of `path` as the index holds it.
fn outline_of(ws: &Workspace, path: &RelPath) -> Option<std::sync::Arc<FileMapL1>> {
    let store = ws.store_read();
    let cache = ws.cache.load_full();
    crate::engine::freshness::indexed_outline(&store, &cache, path).map(|(_, l1)| l1)
}

/// The index in `symbols` of the definition that holds `line` and is named `name`, innermost first.
fn symbol_holding(symbols: &[Symbol], line: u32, name: &str) -> Option<usize> {
    let holds = |symbol: &Symbol| {
        if symbol.scope.has_span() {
            (symbol.scope.span_start_row + 1..=symbol.scope.end_row + 1).contains(&line)
        } else {
            symbol.start_row + 1 == line
        }
    };
    let narrowest = |filter: &dyn Fn(&Symbol) -> bool| {
        symbols
            .iter()
            .enumerate()
            .filter(|(_, symbol)| filter(symbol))
            .min_by_key(|(_, symbol)| symbol.end_byte.saturating_sub(symbol.start_byte))
            .map(|(at, _)| at)
    };
    // Only a definition whose name matches: a reference to a function-local binding resolves to
    // the enclosing function's identifier, which is not the definition the reference names.
    narrowest(&|symbol| holds(symbol) && symbol.name == name)
        .or_else(|| narrowest(&|symbol| symbol.start_row + 1 == line && symbol.name == name))
}

fn enrich_location(ws: &Workspace, location: &mut DefinitionLocation) {
    let Some(l1) = outline_of(ws, &location.path) else {
        return;
    };
    let Some(at) = symbol_holding(&l1.symbols, location.line, &location.name) else {
        return;
    };
    let symbol = &l1.symbols[at];
    let ids = crate::extract::symbol_id::symbol_ids(&l1.language, &l1.symbols);
    location.symbol_id = ids.get(at).cloned();
    location.qualified_name = symbol.scope.qualified_name.clone();
    location.span = symbol.scope.has_span().then(|| SymbolSpan::from(&symbol.scope));
}

fn enrich_implementation(ws: &Workspace, hit: &mut ImplementationHit) {
    let Some(l1) = outline_of(ws, &hit.path) else {
        return;
    };
    let at = l1
        .symbols
        .iter()
        .position(|symbol| symbol.name == hit.impl_type && symbol.start_row + 1 == hit.start_row)
        .or_else(|| {
            l1.symbols
                .iter()
                .position(|symbol| symbol.start_row + 1 == hit.start_row)
        });
    let Some(at) = at else {
        return;
    };
    let symbol = &l1.symbols[at];
    let ids = crate::extract::symbol_id::symbol_ids(&l1.language, &l1.symbols);
    hit.symbol_id = ids.get(at).cloned();
    hit.qualified_name = symbol.scope.qualified_name.clone();
    hit.span = symbol.scope.has_span().then(|| SymbolSpan::from(&symbol.scope));
}

/// The bytes of the indexed files an answer's rows name, read once per file and only when they still
/// hold the indexed content: a row whose file changed keeps its byte column, which is all the index
/// still knows about it, and `stale` makes the answer say so.
struct Sources<'a> {
    ws: &'a Workspace,
    content: Option<&'a ContentSource>,
    loaded: ahash::AHashMap<RelPath, Option<Vec<u8>>>,
    stale: bool,
}

impl<'a> Sources<'a> {
    fn new(ws: &'a Workspace, content: Option<&'a ContentSource>) -> Self {
        Self {
            ws,
            content,
            loaded: ahash::AHashMap::new(),
            stale: false,
        }
    }

    fn source(&mut self, path: &RelPath) -> Option<&[u8]> {
        if !self.loaded.contains_key(path) {
            let loaded = match self.content {
                Some(content) => content.read(path).ok(),
                None => read_indexed_source(self.ws, path),
            };
            if loaded.is_none() {
                self.stale = true;
            }
            self.loaded.insert(path.clone(), loaded);
        }
        self.loaded.get(path).and_then(Option::as_deref)
    }
}

fn read_indexed_source(ws: &Workspace, path: &RelPath) -> Option<Vec<u8>> {
    let store = ws.store_read();
    let entry = store.lookup(path)?;
    let file = IndexedFiles::of(ws).indexed_path(path)?;
    let live = crate::engine::freshness::load(&file, entry.into(), ws.config.scan.max_file_bytes).ok()?;
    live.fresh.then_some(live.bytes)
}

/// What an answer says when `encoding` could not reach a row: the file changed since the scan, so the
/// index's byte column is all there is.
const STALE_ENCODING_NOTE: &str = "`encoding` did not apply to rows in files edited since the scan; those rows keep \
     their byte column";

/// Write every column of `answer` in UTF-16 code units.
fn encode_columns(ws: &Workspace, content: Option<&ContentSource>, answer: &mut CodeRefsResult) {
    let mut sources = Sources::new(ws, content);
    match answer {
        CodeRefsResult::References(response) => encode_hits(&mut sources, &mut response.hits),
        CodeRefsResult::Callers(response) => {
            encode_definition_view(&mut sources, &mut response.definition);
            encode_hits(&mut sources, &mut response.hits);
        }
        CodeRefsResult::Implementations(response) => {
            for hit in &mut response.hits {
                if hit.start_row != 0
                    && let Some(source) = sources.source(&hit.path)
                {
                    hit.start_col = utf16_column(source, hit.start_row - 1, hit.start_col);
                }
                if let Some(span) = hit.span.as_mut() {
                    encode_span(&mut sources, &hit.path, span);
                }
            }
        }
        CodeRefsResult::Definition(response) => {
            if let Some(source) = sources.source(&response.path) {
                response.column = utf16_column(
                    source,
                    response.line.saturating_sub(1),
                    response.column.saturating_sub(1),
                ) + 1;
            }
            if let Some(location) = response.definition.as_mut() {
                encode_location(&mut sources, location);
            }
            for location in &mut response.ambiguous {
                encode_location(&mut sources, location);
            }
        }
        _ => {}
    }
    if sources.stale {
        match answer {
            CodeRefsResult::References(response) => response.notes.push((STALE_ENCODING_NOTE).to_string()),
            CodeRefsResult::Callers(response) => response.notes.push((STALE_ENCODING_NOTE).to_string()),
            CodeRefsResult::Implementations(response) => response.notes.push((STALE_ENCODING_NOTE).to_string()),
            CodeRefsResult::Definition(response) => response.notes.push((STALE_ENCODING_NOTE).to_string()),
            _ => {}
        }
    }
}

fn encode_hits(sources: &mut Sources<'_>, hits: &mut [ReferenceHit]) {
    for hit in hits {
        if hit.line == 0 {
            continue;
        }
        if let Some(source) = sources.source(&hit.path) {
            hit.column = utf16_column(source, hit.line - 1, hit.column);
        }
    }
}

fn encode_definition_view(sources: &mut Sources<'_>, definition: &mut crate::engine::types::refs::DefinitionView) {
    if let Some(source) = sources.source(&definition.path) {
        definition.column = utf16_column(
            source,
            definition.line.saturating_sub(1),
            definition.column.saturating_sub(1),
        ) + 1;
    }
    if let Some(span) = definition.span.as_mut() {
        encode_span(sources, &definition.path, span);
    }
}

fn encode_location(sources: &mut Sources<'_>, location: &mut DefinitionLocation) {
    if let Some(source) = sources.source(&location.path) {
        location.column = utf16_column(
            source,
            location.line.saturating_sub(1),
            location.column.saturating_sub(1),
        ) + 1;
    }
    if let Some(span) = location.span.as_mut() {
        encode_span(sources, &location.path, span);
    }
}

fn encode_span(sources: &mut Sources<'_>, path: &RelPath, span: &mut SymbolSpan) {
    let Some(source) = sources.source(path) else {
        return;
    };
    span.start_col = utf16_column(
        source,
        span.start_line.saturating_sub(1),
        span.start_col.saturating_sub(1),
    ) + 1;
    span.end_col = utf16_column(source, span.end_line.saturating_sub(1), span.end_col.saturating_sub(1)) + 1;
}

/// Body of the `callers` mode: the name scan and the resolved-reference join over this session's
/// store ([`run_find_callers`]).
fn run_callers(ws: &Workspace, params: FindCallersParams) -> Result<FindCallersResponse, EngineError> {
    ws.wait_map_ready();
    let content = ContentSource::of(ws, "code_refs")?;
    let cache = ws.cache.load_full();
    let mut callers = {
        let store = ws.store_read();
        let idx = index_for_code_refs(&store)?;
        run_find_callers(
            &store,
            &*idx,
            IndexedFiles::of(ws).at_content(content.as_ref()),
            &cache,
            params,
            || ws.lifecycle_notice(),
        )?
    };
    flag_listed(ws, &cache, &mut callers.hits);
    Ok(callers)
}

/// Body of `code_refs` relation `importers`: a heuristic reverse lookup over every file's imports.
///
/// Streams the corpus instead of consulting a pre-flattened imports index. That index was a second
/// full copy of every import held for the process lifetime, to save one pass over data this tool
/// alone reads; the pass is now over outlines that the L1 cache serves and immediately drops.
fn run_dependents(
    ws: &Workspace,
    module: String,
    limit: Option<u32>,
    cursor: Option<Cursor>,
    max_tokens: Option<u32>,
) -> Result<DependentsResponse, EngineError> {
    use std::sync::atomic::Ordering;

    ws.wait_map_ready();
    let generation = ws.cache_generation.load(Ordering::Relaxed);
    let skip = match cursor.as_ref() {
        Some(cursor) => {
            let (offset, snapshot) = cursor.decode_in_memory()?;
            if snapshot != generation {
                return Err(EngineError::invalid_argument(
                    "`code_refs`: the index changed since this cursor was issued. Call again without `cursor`.",
                ));
            }
            offset as usize
        }
        None => 0,
    };
    let (limit, limit_clamped) = search_limit(limit, SEARCH_LIMIT_DEFAULT);
    if module.is_empty() {
        return Err(EngineError::invalid_argument(
            "`code_refs`: `name` is empty; pass the module or import path to look for.",
        ));
    }
    let finder = memchr::memmem::Finder::new(module.as_bytes());
    let mut paths: Vec<crate::path::RelPath> = Vec::new();
    let cache = ws.cache.load_full();
    if module.as_bytes().contains(&0) {
        cache.for_each(|path, l1| {
            if crate::extract::l3::imports_mention(&module, &finder, &l1.imports) {
                paths.push(path.clone());
            }
        });
        paths.sort_unstable();
    } else {
        // Path order, so `paths` comes out sorted.
        paths.extend(
            cache
                .terms()
                .iter()
                .filter(|(_, t)| t.mentions_import(&finder))
                .map(|(p, _)| p.clone()),
        );
    }
    let total = paths.len();
    let page: Vec<crate::path::RelPath> = paths.into_iter().skip(skip).take(limit).collect();
    let budgeted = apply_budget(page, max_tokens, ws.token_estimate());
    let next = skip + budgeted.items.len();
    let next_cursor = (next < total).then(|| Cursor::encode_in_memory(next as u64, generation));
    Ok(DependentsResponse {
        total: next_cursor.is_some().then_some(total),
        budgeted: budgeted.budgeted,
        limit_clamped,
        paths: budgeted.items,
        next_cursor,
        notice: ws.lifecycle_notice(),
    })
}
