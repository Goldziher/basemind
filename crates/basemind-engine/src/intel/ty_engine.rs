//! The ty-backed [`NameEngine`] of the `hybrid` and `ty` Python resolver modes (feature
//! `code-intel-ty`): plain names, and optionally attribute accesses, bound to their definitions by
//! ty's semantic model.
//!
//! Each resolve worker thread keeps one ty database for the life of the scan, so typeshed is parsed
//! once per worker instead of once per file. The database holds exactly one repository file, the
//! virtual module [`MODULE`]: the next file overwrites its bytes and the path is synced, so no
//! earlier file can satisfy a later file's import, and the answer for a file never depends on
//! the files the worker resolved before it. A worker whose retained estimate passes
//! [`MAX_RETAINED_BYTES_PER_WORKER`](super::python_hybrid::MAX_RETAINED_BYTES_PER_WORKER) is trimmed by
//! the caller, which drops the database and builds a fresh one on the next file.
//!
//! The engine reads only the focus file and ty's vendored typeshed, never the repository, so a
//! file's facts stay a pure function of its bytes. Definitions outside the focus file (typeshed
//! builtins, unresolved modules) yield no edge.
//!
//! What ty does not answer in `ty_python_semantic` 0.0.23: a `del` target (`reaching_definitions`
//! returns `None`), and a name inside a lambda body or a string annotation that inference skipped.
//! Those uses keep no edge.
//!
//! The ruff and ty crates are internal components with no stable API; their versions move as one
//! set and no ty type leaves this module and [`super::ty_db`].

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ExprAttribute, ExprName, Stmt};
use ruff_text_size::{Ranged as _, TextRange};
use ty_python_semantic::{Db as _, ResolvedDefinition, SemanticModel, definitions_for_attribute};

use super::model::{DegradedReason, ResolvedEdge};
use super::python_hybrid::NameEngine;
use super::stackgraph::skips_stackgraph;
use super::ty_db::TyDb;

/// A conservative estimate of what ty's database retains per byte of source resolved since it was
/// built. Calibrate it with the budget test in `ty_budget_tests.rs` before relying on the trim.
const RETAINED_BYTES_PER_SOURCE_BYTE: u64 = 256;

/// The ty crates' answer for one file: the edges of its plain names and of its attribute accesses.
#[derive(Clone, Default)]
struct Answer {
    names: Vec<ResolvedEdge>,
    attributes: Vec<ResolvedEdge>,
}

/// One worker's database and the bookkeeping the budget needs.
struct Worker {
    db: TyDb,
    resolved_bytes: u64,
    /// The hash of the last source and its answer, so `resolve_names` followed by
    /// `resolve_attributes` on the same bytes analyses the file once.
    last: Option<(u64, Answer)>,
}

thread_local! {
    static WORKER: RefCell<Option<Worker>> = const { RefCell::new(None) };
}

/// ty behind the [`NameEngine`] seam. Stateless: every worker thread owns its database.
#[derive(Debug, Default, Clone, Copy)]
pub struct TyNameEngine;

impl NameEngine for TyNameEngine {
    fn resolve_names(&self, source: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
        analyse(source).map(|answer| answer.names)
    }

    fn resolve_attributes(&self, source: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
        analyse(source).map(|answer| answer.attributes)
    }

    fn retained_bytes(&self) -> u64 {
        WORKER.with_borrow(|worker| {
            worker
                .as_ref()
                .map_or(0, |worker| worker.resolved_bytes.saturating_mul(RETAINED_BYTES_PER_SOURCE_BYTE))
        })
    }

    fn trim(&self) {
        reset_worker();
    }
}

/// Drop the calling worker's database; the next file builds a fresh one.
fn reset_worker() {
    WORKER.with_borrow_mut(|worker| *worker = None);
}

/// The answer for `source` on the calling worker, with a panic inside ty contained: it resets the
/// worker (a database that unwound mid-query is not reused) and degrades the file as `error`.
fn analyse(source: &[u8]) -> Result<Answer, DegradedReason> {
    let text = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if skips_stackgraph(text) {
        return Err(DegradedReason::NodeCap);
    }
    let key = source_key(source);
    let cached = WORKER.with_borrow(|worker| {
        worker
            .as_ref()
            .and_then(|worker| worker.last.as_ref())
            .filter(|(last, _)| *last == key)
            .map(|(_, answer)| answer.clone())
    });
    if let Some(answer) = cached {
        return Ok(answer);
    }
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        WORKER.with_borrow_mut(|slot| -> Result<Answer, DegradedReason> {
            if slot.is_none() {
                *slot = Some(Worker {
                    db: TyDb::new().ok_or(DegradedReason::Error)?,
                    resolved_bytes: 0,
                    last: None,
                });
            }
            let Some(worker) = slot.as_mut() else {
                return Err(DegradedReason::Error);
            };
            let answer = resolve_in(&mut worker.db, text)?;
            worker.resolved_bytes = worker.resolved_bytes.saturating_add(source.len() as u64);
            worker.last = Some((key, answer.clone()));
            Ok(answer)
        })
    }));
    outcome.unwrap_or_else(|_| {
        tracing::warn!("ty panicked while resolving a Python file; the file degrades");
        reset_worker();
        Err(DegradedReason::Error)
    })
}

fn source_key(source: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

/// Write `text` as the database's only file and resolve it.
fn resolve_in(db: &mut TyDb, text: &str) -> Result<Answer, DegradedReason> {
    let file = db.load_module(text).ok_or(DegradedReason::Error)?;
    Ok(answer_for(db, file, text))
}

fn answer_for(db: &TyDb, file: File, text: &str) -> Answer {
    let program_file = db.program_file(file);
    let model = SemanticModel::new(db, program_file);
    let parsed = parsed_module(db, program_file.python_file(db)).load(db);
    let mut uses = Uses::default();
    uses.visit_body(&parsed.syntax().body);

    let mut answer = Answer::default();
    for name in uses.names {
        let Some(resolution) = model.reaching_definitions(name) else {
            continue;
        };
        for definition in resolution.definitions().iter().filter(|definition| definition.file(db) == file) {
            let focus = definition.focus_range(db, &parsed);
            answer.names.push(edge(span(name.range()), span(focus.range()), text));
        }
    }
    for attribute in uses.attributes {
        for resolved in definitions_for_attribute(&model, attribute) {
            let ResolvedDefinition::Definition(definition) = resolved else {
                continue;
            };
            if definition.file(db) != file {
                continue;
            }
            let focus = definition.focus_range(db, &parsed);
            answer
                .attributes
                .push(edge(span(attribute.attr.range()), span(focus.range()), text));
        }
    }
    answer.names.sort_by_key(|edge| edge.use_start);
    answer.attributes.sort_by_key(|edge| edge.use_start);
    answer
}

fn span(range: TextRange) -> (u32, u32) {
    (range.start().to_u32(), range.end().to_u32())
}

/// The edge from `use_range` to the binding identifier inside `definition_range`.
fn edge(use_range: (u32, u32), definition_range: (u32, u32), text: &str) -> ResolvedEdge {
    let (def_start, def_end) = binding_identifier(text, definition_range);
    ResolvedEdge {
        use_start: use_range.0,
        use_end: use_range.1,
        def_start,
        def_end,
    }
}

/// Narrow a definition's focus range to the identifier it binds. ty focuses an import on the whole
/// alias node: `x as y` binds `y` and `import a.b` focuses the dotted path, which binds `a`. A plain
/// assignment, parameter or `with`/`except`/`for` target is focused on its name already.
pub(crate) fn binding_identifier(text: &str, (start, end): (u32, u32)) -> (u32, u32) {
    let Some(slice) = text.get(start as usize..end as usize) else {
        return (start, end);
    };
    let mut words = slice.split_whitespace().rev();
    if let (Some(name), Some("as")) = (words.next(), words.next())
        && let Ok(length) = u32::try_from(name.len())
    {
        return (end - length, end);
    }
    match slice.find('.') {
        Some(dot) if slice[..dot].chars().all(|c| c.is_alphanumeric() || c == '_') && dot > 0 => {
            (start, start + u32::try_from(dot).unwrap_or(0))
        }
        _ => (start, end),
    }
}

/// The names and attribute accesses of a module that ty is asked about.
#[derive(Default)]
struct Uses<'a> {
    names: Vec<&'a ExprName>,
    attributes: Vec<&'a ExprAttribute>,
}

impl<'a> Visitor<'a> for Uses<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::AugAssign(augmented) = stmt
            && let Expr::Name(name) = augmented.target.as_ref()
        {
            self.names.push(name);
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) if name.ctx.is_load() => self.names.push(name),
            Expr::Attribute(attribute) => self.attributes.push(attribute),
            _ => {}
        }
        walk_expr(self, expr);
    }
}

#[cfg(test)]
#[path = "ty_engine_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "ty_gate_tests.rs"]
mod gate;
#[cfg(test)]
#[path = "ty_budget_tests.rs"]
mod budget;
