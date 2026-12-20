//! The ty-backed [`NameEngine`] of the `hybrid` and `ty` Python resolver modes (feature
//! `code-intel-ty`): plain names, and optionally attribute accesses, bound to their definitions by
//! ty's semantic model.
//!
//! The resolve workers share a small pool of ty databases ([`MAX_DATABASES`]) for the life of the
//! scan, so typeshed is parsed once per database instead of once per file or per worker, and ty's
//! resident state does not grow with the worker count while the stack-graph pass runs beside it. The database holds exactly one repository file, the
//! virtual module [`MODULE`]: the next file overwrites its bytes and the path is synced, so no
//! earlier file can satisfy a later file's import, and the answer for a file never depends on
//! the files the worker resolved before it. A database whose retained estimate passes
//! [`MAX_RETAINED_BYTES_PER_WORKER`] is dropped when it is returned to the pool and a fresh one is
//! built for a later file.
//!
//! The engine reads only the focus file and ty's vendored typeshed, never the repository, so a
//! file's facts stay a pure function of its bytes. Definitions outside the focus file (typeshed
//! builtins, unresolved modules) yield no edge.
//!
//! What ty does not answer in `ty_python_semantic` 0.0.25: a `del` target (`reaching_definitions`
//! returns `None`), and a name inside a lambda body or a string annotation that inference skipped.
//! Those uses keep no edge.
//!
//! The ruff and ty crates are internal components with no stable API; their versions move as one
//! set and no ty type leaves this module and [`super::ty_db`].

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use ruff_db::files::File;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ExprAttribute, ExprName, Stmt};
use ruff_text_size::{Ranged as _, TextRange};
use ty_python_semantic::{Db as _, ResolvedDefinition, SemanticModel, definitions_for_attribute};

use super::model::{DegradedReason, ResolvedEdge};
use super::python_hybrid::{MAX_RETAINED_BYTES_PER_WORKER, NameEngine};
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

/// The most ty databases alive at once, whatever the number of resolve workers. Each database holds
/// typeshed's parsed and inferred modules, so one per worker multiplies that state by the worker
/// count while the stack-graph pass of the same files is also resident; a few databases keep ty off
/// the critical path (it is far cheaper than the rules) at a fraction of the memory.
const MAX_DATABASES: usize = 2;

/// One database and the bookkeeping the budget needs.
struct Worker {
    db: TyDb,
    resolved_bytes: u64,
}

impl Worker {
    fn retained_bytes(&self) -> u64 {
        self.resolved_bytes.saturating_mul(RETAINED_BYTES_PER_SOURCE_BYTE)
    }
}

/// The databases shared by the resolve workers: those idle and how many exist in all.
struct Pool {
    idle: Vec<Worker>,
    live: usize,
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    idle: Vec::new(),
    live: 0,
});
static POOL_FREED: Condvar = Condvar::new();

fn lock_pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

thread_local! {
    /// The hash of the last source and its answer, so `resolve_names` followed by
    /// `resolve_attributes` on the same bytes analyses the file once.
    static LAST: RefCell<Option<(u64, Answer)>> = const { RefCell::new(None) };
}

/// A test that forces the build of a new database empties the idle list first, so the failure arm
/// runs whatever the other tests left idle.
#[cfg(test)]
fn evict_idle_for_forced_build(pool: &mut Pool) {
    if super::ty_db::seam::FAIL_NEW.get() {
        let dropped = pool.idle.len();
        pool.idle.clear();
        pool.live -= dropped;
    }
}

#[cfg(not(test))]
const fn evict_idle_for_forced_build(_: &mut Pool) {}

/// A database checked out of the pool. Dropping it without [`Lease::give_back`] (a panic inside ty)
/// discards the database and frees its slot.
struct Lease {
    worker: Option<Worker>,
}

impl Lease {
    /// An idle database, a new one while fewer than [`MAX_DATABASES`] exist, else wait for one.
    fn acquire() -> Result<Self, DegradedReason> {
        let mut pool = lock_pool();
        loop {
            evict_idle_for_forced_build(&mut pool);
            if let Some(worker) = pool.idle.pop() {
                return Ok(Self { worker: Some(worker) });
            }
            if pool.live < MAX_DATABASES {
                pool.live += 1;
                drop(pool);
                let Some(db) = TyDb::new() else {
                    lock_pool().live -= 1;
                    POOL_FREED.notify_one();
                    return Err(DegradedReason::Error);
                };
                return Ok(Self {
                    worker: Some(Worker { db, resolved_bytes: 0 }),
                });
            }
            pool = POOL_FREED.wait(pool).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Return the database for the next file, or drop it when it has retained more than the cap.
    fn give_back(mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let mut pool = lock_pool();
        if worker.retained_bytes() > MAX_RETAINED_BYTES_PER_WORKER {
            pool.live -= 1;
        } else {
            pool.idle.push(worker);
        }
        drop(pool);
        POOL_FREED.notify_one();
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.worker.take().is_some() {
            #[cfg(test)]
            super::ty_db::seam::DISCARDED.with(|count| count.set(count.get() + 1));
            lock_pool().live -= 1;
            POOL_FREED.notify_one();
        }
    }
}

/// ty behind the [`NameEngine`] seam. Stateless: the databases live in a process-wide pool.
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
        lock_pool().idle.iter().map(Worker::retained_bytes).max().unwrap_or(0)
    }

    fn trim(&self) {
        let mut pool = lock_pool();
        let dropped = pool.idle.len();
        pool.idle.clear();
        pool.live -= dropped;
        drop(pool);
        POOL_FREED.notify_all();
    }
}

/// The answer for `source` on a pooled database, with a panic inside ty contained: the database that
/// unwound mid-query is discarded, not reused, and the file degrades as `error`.
fn analyse(source: &[u8]) -> Result<Answer, DegradedReason> {
    let text = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if skips_stackgraph(text) {
        return Err(DegradedReason::NodeCap);
    }
    let key = source_key(source);
    let cached = LAST.with_borrow(|last| {
        last.as_ref()
            .filter(|(last, _)| *last == key)
            .map(|(_, answer)| answer.clone())
    });
    if let Some(answer) = cached {
        return Ok(answer);
    }
    let mut lease = Lease::acquire()?;
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let worker = lease.worker.as_mut().ok_or(DegradedReason::Error)?;
        let answer = resolve_in(&mut worker.db, text)?;
        worker.resolved_bytes = worker.resolved_bytes.saturating_add(source.len() as u64);
        Ok(answer)
    }));
    match outcome {
        Ok(Ok(answer)) => {
            lease.give_back();
            LAST.with_borrow_mut(|last| *last = Some((key, answer.clone())));
            Ok(answer)
        }
        Ok(Err(reason)) => {
            lease.give_back();
            Err(reason)
        }
        Err(_) => {
            tracing::warn!("ty panicked while resolving a Python file; the file degrades");
            Err(DegradedReason::Error)
        }
    }
}

fn source_key(source: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

/// Write `text` as the database's only file and resolve it.
fn resolve_in(db: &mut TyDb, text: &str) -> Result<Answer, DegradedReason> {
    #[cfg(test)]
    assert!(
        !super::ty_db::seam::PANIC_IN_QUERY.replace(false),
        "ty panicked (test hook)"
    );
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
        for definition in resolution
            .definitions()
            .iter()
            .filter(|definition| definition.file(db) == file)
        {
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
            let use_span = span(attribute.attr.range());
            let def_span = attribute_binding(text, span(focus.range()));
            // A `self.x = 1` target is the definition ty finds for itself: not a use of it.
            if def_span == use_span {
                continue;
            }
            answer.attributes.push(ResolvedEdge {
                use_start: use_span.0,
                use_end: use_span.1,
                def_start: def_span.0,
                def_end: def_span.1,
            });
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

/// The identifier an attribute's definition binds. ty focuses an instance attribute assigned as
/// `self.x = 1` on the whole target, so the binding is the segment after the last dot; an import
/// is narrowed like a name, because its dotted path binds the first segment.
fn attribute_binding(text: &str, (start, end): (u32, u32)) -> (u32, u32) {
    let Some(slice) = text.get(start as usize..end as usize) else {
        return (start, end);
    };
    let line_start = text[..start as usize].rfind('\n').map_or(0, |newline| newline + 1);
    let statement = text[line_start..start as usize].trim_start();
    if statement.starts_with("import ") || statement.starts_with("from ") || statement.contains(" as ") {
        return binding_identifier(text, (start, end));
    }
    match slice.rfind('.') {
        Some(dot) if dot + 1 < slice.len() => (start + u32::try_from(dot + 1).unwrap_or(0), end),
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
#[path = "ty_budget_tests.rs"]
mod budget;
#[cfg(test)]
#[path = "ty_failure_tests.rs"]
mod failure;
#[cfg(test)]
#[path = "ty_gate_tests.rs"]
mod gate;
#[cfg(test)]
#[path = "ty_engine_tests.rs"]
mod tests;
