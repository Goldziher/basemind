//! Python resolution through ty (feature `code-intel-ty`): the engine seam, the merge policy of the
//! `hybrid` mode and the per-worker memory budget.
//!
//! ty resolves plain names more precisely than the stack-graph rules; the rules also answer the
//! attribute and member accesses that `hybrid` leaves to them and `ty` takes from ty. The modes of `[code_intel] python_resolver` combine them:
//!
//! - `hybrid`: ty answers plain names, the stack-graph rules answer attribute accesses, and a use
//!   never gets edges from both. An edge of the rules is kept only when its use span is the
//!   identifier after the dot of an attribute expression (`self.method`, `Class.CONST`,
//!   `module.attr`). When ty fails the file keeps the full stack-graph facts; when the rules fail
//!   it keeps ty's edges. The engine and reason of whichever side gave up are recorded.
//! - `ty`: ty answers plain names and attribute accesses (`self.method`, `self._attr`,
//!   `Class.CONST`) and no stack graph is built. A ty failure on a file, in either pass, falls back to
//!   that file's stack-graph facts, and to tree-sitter `locals` when the rules give up too.
//!
//! ty itself is reached through [`NameEngine`]: [`python_resolver::configure`](crate::intel::python_resolver::configure)
//! registers [`TyNameEngine`](crate::intel::ty_engine::TyNameEngine) when none is installed, and an embedder may
//! replace it with [`register_engine`]. With none registered both modes degrade as `unsupported`, so a build without
//! it resolves exactly as `stackgraph` does, with the reason on the file.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, RwLock};

use crate::config::PythonResolver;
use crate::intel::model::{DegradedReason, FileResolvedRefs, GiveUp, ResolveEngine, ResolvedEdge};
use crate::intel::resolve::{degraded, degraded_with};
use crate::lang::{ParseOutcome, parse_with_default_timeout, with_parser};

/// The `(start, end)` byte spans of the attribute accesses of a file.
pub type AttributeUses = Vec<(u32, u32)>;

/// The most memory a ty database may retain per resolve worker once its caches are trimmed.
pub const MAX_RETAINED_BYTES_PER_WORKER: u64 = 150 * 1024 * 1024;

/// The language the engine serves.
const PYTHON: crate::lang::LangId = "python";

/// A plain-name resolver for Python: ty behind a seam, so the merge policy is independent of it.
pub trait NameEngine: Send + Sync {
    /// The intra-file edges of the plain names of `source` (loads, augmented-assignment and `del`
    /// targets), each use bound to the binding identifier of its definition in the same file.
    /// Attribute accesses are not part of the answer.
    ///
    /// # Errors
    ///
    /// The [`DegradedReason`] the file was given up on: `Timeout` when the budget ran out, `Error`
    /// when the database failed.
    fn resolve_names(&self, source: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason>;

    /// The intra-file edges of the attribute accesses of `source` (`self.method`, `Class.CONST`,
    /// `module.attr`), each use being the identifier after the dot. The `ty` mode merges them with
    /// the plain names; `hybrid` leaves attributes to the stack-graph rules until ty's are measured
    /// to match them. An engine without attribute support answers none.
    ///
    /// # Errors
    ///
    /// As [`NameEngine::resolve_names`].
    fn resolve_attributes(&self, _source: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
        Ok(Vec::new())
    }

    /// Bytes the engine's database retains for the calling worker.
    fn retained_bytes(&self) -> u64 {
        0
    }

    /// Drop the caches the calling worker's database keeps between files.
    fn trim(&self) {}
}

static ENGINE: RwLock<Option<Arc<dyn NameEngine>>> = RwLock::new(None);

/// Install the plain-name engine every Python file resolves through in `hybrid` and `ty` mode,
/// replacing the previous one.
pub fn register_engine(engine: Arc<dyn NameEngine>) {
    *ENGINE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(engine);
}

/// Install the built-in ty engine unless an engine is already registered.
pub(crate) fn register_default_engine() {
    let mut slot = ENGINE.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(Arc::new(crate::intel::ty_engine::TyNameEngine));
    }
}

fn registered() -> Option<Arc<dyn NameEngine>> {
    ENGINE.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// What the policy needs from the other engines; the fields are plain functions so tests drive the
/// policy with canned output.
pub(crate) struct Sides {
    /// The stack-graph facts of the file.
    pub stackgraph: fn(&[u8]) -> Result<FileResolvedRefs, GiveUp>,
    /// The imports, exports and re-exports of the file, without any edge.
    pub imports: fn(&[u8]) -> FileResolvedRefs,
    /// The tree-sitter `locals` facts of the file.
    pub locals: fn(&[u8]) -> FileResolvedRefs,
    /// The `(start, end)` bytes of the identifier after the dot of every attribute expression.
    pub attribute_uses: fn(&[u8]) -> Result<AttributeUses, DegradedReason>,
}

/// The engines compiled into the core.
const BUILT_IN: Sides = Sides {
    stackgraph: |source| {
        crate::intel::stackgraph::resolve_stackgraph_diagnosed(PYTHON, source).map_err(|failure| failure.give_up())
    },
    imports: |source| {
        let mut out = FileResolvedRefs::new(PYTHON);
        crate::intel::stackgraph::populate_imports_exports(PYTHON, source, &mut out);
        out
    },
    locals: |source| crate::intel::resolve::resolve_via_locals(PYTHON, source),
    attribute_uses,
};

/// Resolve a Python file under `mode`: `hybrid` or `ty`. `ruff` is answered upstream by ruff's
/// semantic model and reaches here only for a file ruff could not parse, which the stack graph resolves.
pub(crate) fn resolve(mode: PythonResolver, source: &[u8]) -> FileResolvedRefs {
    resolve_with(mode, registered().as_deref(), source, &BUILT_IN)
}

pub(crate) fn resolve_with(
    mode: PythonResolver,
    engine: Option<&dyn NameEngine>,
    source: &[u8],
    sides: &Sides,
) -> FileResolvedRefs {
    if matches!(mode, PythonResolver::Stackgraph | PythonResolver::Ruff) {
        return (sides.stackgraph)(source).unwrap_or_else(|give_up| degraded_with((sides.locals)(source), give_up));
    }
    let names = engine.map_or(Err(DegradedReason::Unsupported), |engine| {
        let mut names = contained(engine, source, |engine, source| engine.resolve_names(source));
        if mode == PythonResolver::Ty {
            names = names.and_then(|mut edges| {
                edges.extend(contained(engine, source, |engine, source| {
                    engine.resolve_attributes(source)
                })?);
                Ok(edges)
            });
        }
        if engine.retained_bytes() > MAX_RETAINED_BYTES_PER_WORKER {
            engine.trim();
        }
        names
    });
    match (mode, names) {
        (PythonResolver::Stackgraph | PythonResolver::Ruff, _) => unreachable!("answered above"),
        (PythonResolver::Ty, Ok(edges)) => ty_facts(edges, source, sides),
        (PythonResolver::Ty, Err(reason)) => match (sides.stackgraph)(source) {
            Ok(full) => degraded(full, reason),
            Err(_) => degraded((sides.locals)(source), reason),
        },
        (PythonResolver::Hybrid, Ok(edges)) => hybrid_facts(edges, source, sides),
        (PythonResolver::Hybrid, Err(reason)) => match (sides.stackgraph)(source) {
            Ok(full) => degraded(full, reason),
            Err(_) => degraded((sides.locals)(source), reason),
        },
    }
}

/// One question put to a [`NameEngine`]: names or attributes.
type Ask = fn(&dyn NameEngine, &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason>;

/// Run the engine, turning a panic into an `error` degradation instead of a failed scan worker.
fn contained(engine: &dyn NameEngine, source: &[u8], ask: Ask) -> Result<Vec<ResolvedEdge>, DegradedReason> {
    catch_unwind(AssertUnwindSafe(|| ask(engine, source))).unwrap_or_else(|_| {
        tracing::warn!("ty name engine panicked; the file degrades");
        Err(DegradedReason::Error)
    })
}

/// ty's edges and the file's own import and export facts.
fn ty_facts(edges: Vec<ResolvedEdge>, source: &[u8], sides: &Sides) -> FileResolvedRefs {
    let mut facts = (sides.imports)(source);
    facts.intra = edges;
    facts.intra.sort_by_key(|edge| edge.use_start);
    facts.engine = Some(ResolveEngine::Ty);
    facts
}

/// ty's edges joined with the stack-graph edges of attribute accesses; ty's facts alone, with the
/// reason, when the rules cannot answer.
fn hybrid_facts(edges: Vec<ResolvedEdge>, source: &[u8], sides: &Sides) -> FileResolvedRefs {
    let stackgraph = (sides.stackgraph)(source);
    let attributes = (sides.attribute_uses)(source);
    match (stackgraph, attributes) {
        (Ok(mut facts), Ok(attributes)) => {
            facts.intra = merge(edges, std::mem::take(&mut facts.intra), &attributes);
            facts.engine = Some(ResolveEngine::TyStackgraph);
            facts
        }
        (Err(give_up), _) => degraded_with(ty_facts(edges, source, sides), give_up),
        (_, Err(reason)) => degraded(ty_facts(edges, source, sides), reason),
    }
}

/// ty's edges, plus the stack-graph edges whose use is an attribute identifier and that ty left
/// unanswered, ordered by use position.
fn merge(ty: Vec<ResolvedEdge>, stackgraph: Vec<ResolvedEdge>, attributes: &[(u32, u32)]) -> Vec<ResolvedEdge> {
    let attributes: HashSet<(u32, u32)> = attributes.iter().copied().collect();
    let answered: HashSet<u32> = ty.iter().map(|edge| edge.use_start).collect();
    let mut merged = ty;
    merged.extend(
        stackgraph
            .into_iter()
            .filter(|edge| attributes.contains(&(edge.use_start, edge.use_end)) && !answered.contains(&edge.use_start)),
    );
    merged.sort_by_key(|edge| edge.use_start);
    merged
}

/// The `(start, end)` bytes of the identifier after the dot of every attribute expression.
fn attribute_uses(source: &[u8]) -> Result<Vec<(u32, u32)>, DegradedReason> {
    let Ok(ParseOutcome::Ok(tree)) = with_parser(PYTHON, |parser| parse_with_default_timeout(parser, source)) else {
        return Err(DegradedReason::Error);
    };
    let mut spans = Vec::new();
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        if node.kind() == "attribute"
            && let Some(name) = node.child_by_field_name("attribute")
            && let (Ok(start), Ok(end)) = (u32::try_from(name.start_byte()), u32::try_from(name.end_byte()))
        {
            spans.push((start, end));
        }
        pending.extend((0..node.child_count()).filter_map(|index| node.child(index)));
    }
    spans.sort_unstable();
    Ok(spans)
}

#[cfg(test)]
#[path = "python_hybrid_tests.rs"]
mod tests;
