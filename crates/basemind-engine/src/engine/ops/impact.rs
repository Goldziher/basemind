//! `basemind code impact` (#121): the files that depend on a file, on the files defining a symbol,
//! or on the files a change touches, walked through the file-level import graph by depth; the files
//! the targets import; and for a symbol the call sites that reach it (graded by how each was
//! resolved) and the calls it makes.

use ahash::AHashSet;

use crate::engine::call_control::CallControl;
use crate::engine::error::EngineError;
use crate::engine::freshness;
use crate::engine::import_graph::{DEPTH_MAX, Direction, ImportGraph, NodeId, Tiers, WalkLimits, import_graph};
use crate::engine::rev_source::{RevisionRead, read_query_index};
use crate::engine::scope::{ChangeSpec, change_scope};
use crate::engine::timing::elapsed_us;
use crate::engine::types::code::kind_to_str;
use crate::engine::types::graph::{ImpactBuckets, ImpactDefinition, ImpactHit, ImpactParams, ImpactResponse};
use crate::engine::workspace::Workspace;
use crate::path::RelPath;

use super::graph_report::{coverage, index_not_ready, notes, tiers};
use super::impact_calls::{downstream, upstream};
use super::impact_order;

/// Definitions of one name a symbol target reads.
const SYMBOL_DEFINITIONS_MAX: usize = 256;
/// Hex characters of a `symbol_id`.
const SYMBOL_ID_LEN: usize = 32;

/// The files the walk starts from, and what named them.
struct Targets {
    kind: &'static str,
    truncated: bool,
    paths: Vec<RelPath>,
    definitions: Vec<ImpactDefinition>,
    scope_files: Option<usize>,
}

impl Workspace {
    /// `basemind code impact`: the files that import the target files and the files they import,
    /// transitively to `depth`, and for a symbol its graded callers and calls.
    pub fn code_impact(&self, p: ImpactParams) -> Result<ImpactResponse, EngineError> {
        self.code_impact_until(p, &CallControl::default())
    }

    /// [`Workspace::code_impact`] that stops with [`EngineError::Cancelled`] once `control` says so:
    /// before the target is resolved, after it, after the import graph is built, and before the
    /// call-level answer of a symbol.
    pub fn code_impact_until(&self, mut p: ImpactParams, control: &CallControl) -> Result<ImpactResponse, EngineError> {
        control.check()?;
        let started = std::time::Instant::now();
        let named = usize::from(p.path.is_some()) + usize::from(p.symbol.is_some()) + usize::from(p.diff.is_some());
        if named != 1 {
            return Err(shape("name exactly one target"));
        }
        if p.depth.is_some_and(|depth| depth == 0 || depth > DEPTH_MAX) {
            return Err(shape(&format!("`depth` is 1 to {DEPTH_MAX}")));
        }
        let revision = RevisionRead::capture(&self.store_read(), "code impact")?;
        let id_pin = pin_from_symbol_id(self, &mut p)?;
        let limits = WalkLimits::new(p.depth);
        let tiers = tiers(p.include_type_imports, p.include_module_decls, true);
        let symbol = p.symbol.clone();
        let follow_name_unique = p.follow_name_unique;
        let changed_symbols = if p.symbols {
            let Some(diff) = p.diff.as_deref() else {
                return Err(shape("`symbols` needs a `diff`"));
            };
            Some(self.change_impact_at(diff, tiers)?)
        } else {
            None
        };
        let pin = match id_pin {
            Some(pin) => Some(pin),
            None => pin_of(&p)?,
        };
        let targets = if let Some(path) = p.path {
            file_target(self, path)?
        } else if let Some(name) = p.symbol {
            symbol_target(self, &name, pin.as_ref())?
        } else {
            diff_target(self, p.diff.as_deref().unwrap_or_default())?
        };
        control.check()?;
        let graph = import_graph(self)?;
        control.check()?;
        let mut response = answer(&graph, targets, limits, tiers);
        response.coverage.resolution_degraded = self.resolution_degraded();
        control.check()?;
        if let Some(name) = symbol {
            add_calls(self, &mut response, &name, limits.depth, follow_name_unique);
        }
        response.changes = changed_symbols;
        impact_order::finish(&mut response, &crate::config::PathRoles::from_scan(&self.config.scan));
        response.notice = self.lifecycle_notice();
        response.elapsed_us = elapsed_us(started);
        if let Some(revision) = revision {
            revision.verify(&self.store_read(), "code impact")?;
        }
        Ok(response)
    }
}

/// The definition a symbol target is pinned to: its file and, when given, its first line.
pub(crate) struct Pin {
    pub(crate) path: RelPath,
    pub(crate) line: Option<u32>,
}

impl Pin {
    fn matches(&self, definition: &ImpactDefinition) -> bool {
        definition.path == self.path && self.line.is_none_or(|line| definition.line == line)
    }
}

/// The pin `symbol_path` and `symbol_line` name, refused when they lack a `symbol` to pin.
fn pin_of(p: &ImpactParams) -> Result<Option<Pin>, EngineError> {
    match (&p.symbol_path, p.symbol_line) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(shape("`symbol_line` needs `symbol_path`")),
        (Some(_), _) if p.symbol.is_none() => Err(shape("`symbol_path` pins a `symbol`; name one")),
        (Some(path), line) => Ok(Some(Pin {
            path: path.clone(),
            line,
        })),
    }
}

/// Whether `text` is a `symbol_id`: 32 lowercase hex characters, as `code outline` lists them.
pub(crate) fn is_symbol_id(text: &str) -> bool {
    text.len() == SYMBOL_ID_LEN && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// When `p.symbol` is a `symbol_id`, replace it by the definition's name and return the pin to that
/// one definition. A `symbol_path` or `symbol_line` beside an id is refused: the id already pins.
fn pin_from_symbol_id(ws: &Workspace, p: &mut ImpactParams) -> Result<Option<Pin>, EngineError> {
    let Some(id) = p.symbol.as_deref().filter(|symbol| is_symbol_id(symbol)) else {
        return Ok(None);
    };
    if p.symbol_path.is_some() || p.symbol_line.is_some() {
        return Err(shape(
            "a `symbol_id` pins one definition; drop `symbol_path` and `symbol_line`",
        ));
    }
    let (name, pin) = resolve_symbol_id(ws, "code impact", id)?;
    p.symbol = Some(name);
    Ok(Some(pin))
}

/// The name and place of the indexed definition whose `symbol_id` is `id`.
///
/// A `symbol_id` names a definition's identity — language, qualified name, kind and parameter types
/// — not its file, so two identical definitions in different files carry the same id. Resolving one
/// of them by index iteration order would make the answer depend on hash order: the id is refused
/// when it names more than one definition, listing each place, the same rule [`pick_symbol`] applies
/// to a name several definitions share.
///
/// [`pick_symbol`]: crate::engine::pick::pick_symbol
pub(crate) fn resolve_symbol_id(ws: &Workspace, tool: &str, id: &str) -> Result<(String, Pin), EngineError> {
    let mut found: Vec<crate::engine::symbol_id_cache::IdPlace> = ws.symbol_ids.places(ws, id).unwrap_or_default();
    found.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    match found.len() {
        0 => Err(EngineError::invalid_argument(format!(
            "`{tool}`: no indexed definition has the symbol_id `{id}`; list a file's ids with `basemind code \
             outline`, or pass the symbol's name"
        ))),
        1 => {
            let place = found.remove(0);
            Ok((
                place.name,
                Pin {
                    path: place.path,
                    line: Some(place.line),
                },
            ))
        }
        count => {
            let listed: Vec<String> = found
                .iter()
                .map(|place| format!("{} at {}:{}", place.name, place.path, place.line))
                .collect();
            Err(EngineError::invalid_argument(format!(
                "`{tool}`: the symbol_id `{id}` names {count} definitions: {}; pass the symbol's name with its \
                 path and line to pin one",
                listed.join(", ")
            )))
        }
    }
}

fn shape(problem: &str) -> EngineError {
    EngineError::invalid_argument(format!(
        "`code impact`: {problem}; pass a file `path`, a `symbol` name, or a `diff` (a revision, \"\" for HEAD, \
         `A..B` or `A...B`), with an optional `depth`"
    ))
}

fn file_target(ws: &Workspace, path: RelPath) -> Result<Targets, EngineError> {
    let store = ws.store_read();
    if !store.index.files.contains_key(&path) {
        return Err(crate::engine::files::not_indexed_in(
            &store,
            &ws.root,
            "code impact",
            &path,
        ));
    }
    Ok(Targets {
        kind: "file",
        truncated: false,
        paths: vec![path],
        definitions: Vec::new(),
        scope_files: None,
    })
}

/// Every file defining `name`, exactly, or only the definition `pin` names.
fn symbol_target(ws: &Workspace, name: &str, pin: Option<&Pin>) -> Result<Targets, EngineError> {
    let store = ws.store_read();
    let Some(view) = read_query_index(&store, "code impact")? else {
        drop(store);
        return Err(index_not_ready(ws, "code impact").unwrap_or_else(|| {
            EngineError::busy("the symbol lookup needs the index, which another basemind process holds: retry")
        }));
    };
    let cache = ws.cache.load_full();
    let mut found: Vec<ImpactDefinition> = view
        .symbols_by_name_lookup(name, SYMBOL_DEFINITIONS_MAX + 1)
        .into_iter()
        .filter(|(found, _, path, _)| found == name && store.index.files.contains_key(path))
        .filter_map(|(_, kind, path, start_byte)| {
            let (_, l1) = freshness::indexed_outline(&store, &cache, &path)?;
            let symbol = l1
                .symbols
                .iter()
                .find(|symbol| symbol.start_byte == start_byte && symbol.name == name)?;
            Some(ImpactDefinition {
                path,
                kind: (kind_to_str(kind)).to_string(),
                line: symbol.start_row + 1,
            })
        })
        .collect();
    found.retain(|definition| pin.is_none_or(|pin| pin.matches(definition)));
    let truncated = found.len() > SYMBOL_DEFINITIONS_MAX;
    found.truncate(SYMBOL_DEFINITIONS_MAX);
    let mut definitions = found;
    if definitions.is_empty() {
        drop(view);
        drop(store);
        if let Some(refusal) = index_not_ready(ws, "code impact") {
            return Err(refusal);
        }
        if let Some(pin) = pin {
            let line = pin.line.map_or_else(String::new, |line| format!(":{line}"));
            return Err(EngineError::invalid_argument(format!(
                "`code impact`: no definition named `{name}` at {}{line} is indexed; find its path and line with \
                 `basemind code symbols {name}`",
                pin.path
            )));
        }
        return Err(EngineError::invalid_argument(format!(
            "`code impact`: no definition named `{name}` is indexed; find the exact name with `basemind code \
             symbols {name} --fuzzy`, or pass a file path"
        )));
    }
    definitions.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    definitions.dedup();
    let mut paths: Vec<RelPath> = definitions.iter().map(|definition| definition.path.clone()).collect();
    paths.dedup();
    Ok(Targets {
        kind: "symbol",
        truncated,
        paths,
        definitions,
        scope_files: None,
    })
}

/// The indexed files a change touches.
fn diff_target(ws: &Workspace, diff: &str) -> Result<Targets, EngineError> {
    let spec = ChangeSpec::parse(diff)?;
    if spec.importers {
        return Err(shape(
            "drop `+importers`: impact already walks the importers of the change",
        ));
    }
    let repo = ws
        .repo
        .as_ref()
        .ok_or_else(|| EngineError::unavailable("`code impact` with a diff needs a git repository"))?;
    let scope = change_scope(repo, &spec.base)?;
    let store = ws.store_read();
    let mut paths: Vec<RelPath> = scope
        .paths()
        .iter()
        .filter(|path| store.index.files.contains_key(*path))
        .cloned()
        .collect();
    paths.sort_unstable();
    Ok(Targets {
        kind: "diff",
        truncated: false,
        paths,
        definitions: Vec::new(),
        scope_files: Some(scope.len()),
    })
}

/// The call-level answer of a symbol target: its callers over proven edges and the calls it makes.
fn add_calls(ws: &Workspace, response: &mut ImpactResponse, name: &str, depth: u8, follow_name_unique: bool) {
    let callers = upstream(ws, &response.definitions, name, depth, follow_name_unique);
    let callees = downstream(ws, &response.definitions, name);
    response.callers = callers.rows;
    response.callers_truncated_reason = (callers.truncated).map(str::to_string);
    response.calls = callees.rows;
    response.notes.extend(callers.notes);
    response.notes.extend(callees.notes);
    if callees.truncated {
        response.notes.push("calls: more calls than are listed".to_string());
    }
}

/// The walk from `targets`, without the lifecycle notice and timing the caller adds.
fn answer(graph: &ImportGraph, targets: Targets, limits: WalkLimits, tiers: Tiers) -> ImpactResponse {
    let mut starts: Vec<NodeId> = Vec::new();
    let mut not_in_graph: Vec<RelPath> = Vec::new();
    for path in &targets.paths {
        match graph.node(&path.to_str_lossy()) {
            Some(node) => starts.push(node),
            None => not_in_graph.push(path.clone()),
        }
    }
    let walk = graph.walk(&starts, Direction::Importers, limits, tiers);
    let imports = graph.walk(&starts, Direction::Dependencies, limits, tiers);
    let in_cycle: AHashSet<NodeId> = graph.cycles(tiers).into_iter().flatten().collect();
    let hits = |walk: &crate::engine::import_graph::Walk| -> Vec<ImpactHit> {
        walk.reached
            .iter()
            .map(|hit| ImpactHit {
                path: graph.path(hit.node).clone(),
                depth: hit.depth,
                via: graph.path(hit.via).clone(),
                in_cycle: in_cycle.contains(&hit.node),
            })
            .collect()
    };
    let affected = hits(&walk);
    let dependencies = hits(&imports);
    let mut targets_in_cycles: Vec<RelPath> = starts
        .iter()
        .filter(|node| in_cycle.contains(node))
        .map(|&node| graph.path(node).clone())
        .collect();
    targets_in_cycles.sort_unstable();
    ImpactResponse {
        target: (targets.kind).to_string(),
        targets: targets.paths,
        targets_truncated: targets.truncated,
        definitions: targets.definitions,
        scope_files: targets.scope_files,
        targets_in_cycles,
        not_in_graph,
        depth: limits.depth,
        affected_files: affected.len(),
        affected,
        truncated: walk.truncated.is_some(),
        truncated_reason: (walk.truncated.map(|cut| cut.reason())).map(str::to_string),
        callers: Vec::new(),
        callers_truncated_reason: None,
        dependencies,
        dependencies_truncated_reason: (imports.truncated.map(|cut| cut.reason())).map(str::to_string),
        calls: Vec::new(),
        impacted_files: 0,
        buckets: ImpactBuckets::default(),
        order: Vec::new(),
        changes: None,
        coverage: coverage(graph),
        notes: notes(graph),
        notice: None,
        elapsed_us: 0,
    }
}

#[cfg(test)]
#[path = "impact_tests.rs"]
mod tests;

#[cfg(all(test, any(feature = "code-intel-js", feature = "code-intel-stack")))]
#[path = "impact_import_join_tests.rs"]
mod import_join_tests;
