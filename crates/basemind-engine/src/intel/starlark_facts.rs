//! Starlark name resolution over `starlark_syntax`'s parse tree (feature `code-intel-starlark`).
//!
//! A file's facts are a pure function of its bytes:
//!
//! - **`intra`**: every use of a name bound in the file, joined to its first binding in the
//!   innermost scope that has one. Starlark's scopes are the module, each `def` (its parameters and
//!   every name assigned anywhere in its body, so a use before the assignment is still the local),
//!   each `lambda` (its parameters) and each comprehension (its loop variables; the first `for`
//!   iterable is evaluated outside it). Names no scope binds (builtins, `native`, rule functions the
//!   file does not define) get no edge.
//! - **Labels**: a `":name"` string in a keyword argument of a call at the top of the file (alone, in
//!   a list or in a sum of lists) refers to the target whose `name = "name"` argument a top-level
//!   call, assigned or not, carries. Targets are a namespace of their own and never bind a variable.
//! - **`imports`**: one per `load()` symbol; `specifier` is the label and `local_start` the offset
//!   of the bound name (the symbol string's content, or the alias identifier). The `load()` binding
//!   is the definition a use of the loaded name resolves to, which the cross-file join carries on to
//!   the defining file through `module_starlark`'s label resolution.
//! - **`exports`**: the names another file can `load()`: every module-level binding that does not
//!   start with `_` (Starlark's privacy rule), the first binding of each name. A loaded name is not
//!   re-exported. A public `s = struct(member = fn)` also exports `s.member`, at the definition of `fn`.
//! - **Struct members**: `s.member` binds to the definition of `fn` in the file that builds `s`, also
//!   through a loaded `s`; see [`structs`].
//!
//! One dialect parses every file: the standard one plus keyword-only parameters and top-level
//! `if`/`for`, so Bazel `BUILD` and `.bzl` files and Buck and Tilt files parse alike. The dialect
//! is not part of the cache key because it does not depend on the file name.
//!
//! The engine is chosen by `[code_intel] starlark_resolver`; see [`select_engine`].

use std::sync::atomic::{AtomicBool, Ordering};

use ahash::AHashMap;
use starlark_syntax::codemap::Span;
use starlark_syntax::syntax::ast::{
    ArgumentP, AssignTarget, AstExpr, AstLiteral, AstNoPayload, AstStmt, AstString, BinOp, CallArgsP, Clause, DefP,
    ExprP, ForClause, Load, ParameterP, StmtP,
};
use starlark_syntax::syntax::{AstModule, Dialect};

use crate::config::StarlarkResolver;
use crate::intel::model::{DegradedReason, ExportEdge, FileResolvedRefs, ImportEdge, ResolveEngine, ResolvedEdge};

/// The deepest statement and expression nesting the walk follows before the file degrades.
const MAX_DEPTH: usize = 96;

/// Mixed into the resolve cache's ruleset stamp so facts computed by this engine and by the
/// stack graph never share a cache key.
const ENGINE_STAMP: u32 = 0x5354_4c4b;

static ENGINE_SELECTED: AtomicBool = AtomicBool::new(true);

/// Choose the engine that resolves Starlark files. Process-wide, set once before the resolve pass.
pub(crate) fn select_engine(resolver: StarlarkResolver) {
    ENGINE_SELECTED.store(resolver == StarlarkResolver::Starlark, Ordering::Relaxed);
}

/// Whether Starlark files resolve through `starlark_syntax` rather than the stack graph.
pub(crate) fn engine_selected() -> bool {
    ENGINE_SELECTED.load(Ordering::Relaxed)
}

/// The cache stamp of this engine's facts, derived from the stack-graph ruleset stamp so an edit to
/// either engine's rules is a miss. Never zero.
pub(crate) fn engine_stamp(ruleset_stamp: u32) -> u32 {
    (ruleset_stamp ^ ENGINE_STAMP).max(1)
}

#[path = "starlark_facts_structs.rs"]
mod structs;

/// A binding's identifier span.
#[derive(Clone, Copy)]
struct Def {
    start: u32,
    end: u32,
}

impl Def {
    fn of(span: Span) -> Self {
        Self {
            start: span.begin().get(),
            end: span.end().get(),
        }
    }
}

type Scope = AHashMap<String, Def>;

/// A name a `load()` statement binds.
struct LoadBinding {
    local: String,
    imported: String,
    def: Def,
}

/// Resolve one Starlark file. Fails with [`DegradedReason::NonUtf8`] for bytes that are not UTF-8,
/// [`DegradedReason::Error`] when the parser rejects the file and [`DegradedReason::NodeCap`] when
/// the nesting exceeds [`MAX_DEPTH`]; the caller falls back to the stack-graph facts.
pub(crate) fn resolve(source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    let text = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if bracket_depth(source) > MAX_DEPTH {
        return Err(DegradedReason::NodeCap);
    }
    let module = AstModule::parse("", text.to_owned(), &dialect()).map_err(|error| {
        tracing::debug!(%error, "starlark: parse failed");
        DegradedReason::Error
    })?;
    let root = module.statement();

    let mut module_scope = Scope::default();
    bind_stmt(&mut module_scope, root, source, true);
    let mut walker = Walker {
        scopes: vec![module_scope],
        structs: structs::struct_values(root),
        loads: loaded_names(root, source),
        member_imports: Vec::new(),
        edges: Vec::new(),
        depth: 0,
        overflowed: false,
    };
    walker.stmt(root);
    if walker.overflowed {
        return Err(DegradedReason::NodeCap);
    }

    let mut out = FileResolvedRefs::new("starlark");
    out.intra = walker.edges;
    out.intra.extend(label_edges(root, source));
    out.intra.sort_by_key(|edge| edge.use_start);
    out.imports = import_edges(root, source);
    out.imports.append(&mut walker.member_imports);
    out.exports = export_edges(root, source);
    out.engine = Some(ResolveEngine::Starlark);
    Ok(out)
}

/// The deepest bracket nesting of `source`, counted over the raw bytes (a bracket inside a string
/// counts too, which only makes the guard stricter). It runs before the parser, whose own recursion
/// has no bound a hostile file could not exceed.
fn bracket_depth(source: &[u8]) -> usize {
    let (mut depth, mut deepest) = (0usize, 0usize);
    for byte in source {
        match byte {
            b'(' | b'[' | b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

fn dialect() -> Dialect {
    Dialect {
        enable_keyword_only_arguments: true,
        enable_top_level_stmt: true,
        ..Dialect::Standard
    }
}

fn import_edges(root: &AstStmt, source: &[u8]) -> Vec<ImportEdge> {
    let mut loads = Vec::new();
    collect_loads(root, &mut loads);
    loads
        .into_iter()
        .flat_map(|load| {
            let specifier = load.module.node.clone();
            load_bindings(load, source).into_iter().map(move |binding| ImportEdge {
                local: binding.local,
                specifier: specifier.clone(),
                imported: Some(binding.imported),
                is_type: false,
                local_start: binding.def.start,
                module_only: false,
            })
        })
        .filter(|edge| !edge.specifier.is_empty() && !edge.local.is_empty())
        .collect()
}

fn loaded_names(root: &AstStmt, source: &[u8]) -> AHashMap<String, structs::LoadedName> {
    let mut loads = Vec::new();
    collect_loads(root, &mut loads);
    let mut names = AHashMap::new();
    for load in loads {
        for binding in load_bindings(load, source) {
            names.entry(binding.local).or_insert(structs::LoadedName {
                def: binding.def,
                specifier: load.module.node.clone(),
                imported: binding.imported,
            });
        }
    }
    names
}

fn export_edges(root: &AstStmt, source: &[u8]) -> Vec<ExportEdge> {
    let mut scope = Scope::default();
    bind_stmt(&mut scope, root, source, false);
    let members = structs::member_exports(&structs::struct_values(root), &scope);
    let mut exports: Vec<ExportEdge> = scope
        .into_iter()
        .filter(|(name, _)| !name.starts_with('_'))
        .map(|(name, def)| ExportEdge {
            name,
            name_start: def.start,
        })
        .collect();
    exports.extend(members);
    exports.sort_by_key(|export| export.name_start);
    exports
}

/// The calls at the top of the file, as statements or as the value of an assignment.
fn top_level_calls(root: &AstStmt) -> Vec<&CallArgsP<AstNoPayload>> {
    let statements = match &root.node {
        StmtP::Statements(stmts) => stmts.as_slice(),
        _ => std::slice::from_ref(root),
    };
    statements
        .iter()
        .filter_map(|stmt| {
            let expr = match &stmt.node {
                StmtP::Expression(expr) => expr,
                StmtP::Assign(assign) => &assign.rhs,
                _ => return None,
            };
            match &expr.node {
                ExprP::Call(_, call) => Some(call),
                _ => None,
            }
        })
        .collect()
}

fn string_literal(expr: &AstExpr) -> Option<&AstString> {
    match &expr.node {
        ExprP::Literal(AstLiteral::String(text)) => Some(text),
        _ => None,
    }
}

/// The `":name"` strings an argument value refers to: the string itself, the strings of a list, or
/// those of the lists of a sum. A bare string inside a sum is not a label.
fn label_strings<'a>(expr: &'a AstExpr, in_sum: bool, out: &mut Vec<&'a AstString>) {
    match &expr.node {
        ExprP::Literal(_) if !in_sum => out.extend(string_literal(expr)),
        ExprP::List(items) => out.extend(items.iter().filter_map(string_literal)),
        ExprP::Op(left, BinOp::Add, right) => {
            label_strings(left, true, out);
            label_strings(right, true, out);
        }
        _ => {}
    }
}

/// Whether `text` reads as a label of this package: a `:` and a name of the characters Bazel allows
/// in a target name. A bare string may be a file and `//pkg:name` names another package.
fn is_label(text: &str) -> bool {
    text.strip_prefix(':').is_some_and(|name| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '+' | '=' | ',' | '-'))
    })
}

/// The edges from `":name"` strings to the `name = "name"` target they name in this file.
fn label_edges(root: &AstStmt, source: &[u8]) -> Vec<ResolvedEdge> {
    let calls = top_level_calls(root);
    let mut targets: AHashMap<&str, Def> = AHashMap::new();
    for call in &calls {
        for arg in &call.args {
            if let ArgumentP::Named(key, value) = &arg.node
                && key.node == "name"
                && let Some(name) = string_literal(value)
            {
                targets
                    .entry(name.node.as_str())
                    .or_insert_with(|| symbol_content(name.span, &name.node, source));
            }
        }
    }
    let mut labels = Vec::new();
    for call in &calls {
        for arg in &call.args {
            if let ArgumentP::Named(_, value) = &arg.node {
                label_strings(value, false, &mut labels);
            }
        }
    }
    labels
        .into_iter()
        .filter(|label| is_label(&label.node))
        .filter_map(|label| {
            let target = targets.get(&label.node[1..])?;
            let reference = symbol_content(label.span, &label.node, source);
            Some(ResolvedEdge {
                use_start: reference.start,
                use_end: reference.end,
                def_start: target.start,
                def_end: target.end,
            })
        })
        .collect()
}

/// The `load()` statements of the module, wherever the top-level control flow puts them.
fn collect_loads<'a>(stmt: &'a AstStmt, out: &mut Vec<&'a Load>) {
    match &stmt.node {
        StmtP::Load(load) => out.push(load),
        StmtP::Statements(stmts) => stmts.iter().for_each(|stmt| collect_loads(stmt, out)),
        StmtP::If(_, body) => collect_loads(body, out),
        StmtP::IfElse(_, branches) => {
            collect_loads(&branches.0, out);
            collect_loads(&branches.1, out);
        }
        StmtP::For(for_stmt) => collect_loads(&for_stmt.body, out),
        _ => {}
    }
}

/// The names a `load()` binds. A bare symbol string binds itself, so its binding is the string's
/// content; `alias = "symbol"` binds the alias identifier.
fn load_bindings(load: &Load, source: &[u8]) -> Vec<LoadBinding> {
    load.args
        .iter()
        .map(|arg| {
            let name = arg.local.node.ident.clone();
            let span = arg.local.span;
            let def = if span == arg.their.span {
                symbol_content(span, &name, source)
            } else {
                Def::of(span)
            };
            LoadBinding {
                local: name,
                imported: arg.their.node.clone(),
                def,
            }
        })
        .collect()
}

/// The span of `name` inside the string literal at `literal`: after its prefix and opening quote.
fn symbol_content(literal: Span, name: &str, source: &[u8]) -> Def {
    let begin = literal.begin().get() as usize;
    let end = (literal.end().get() as usize).min(source.len());
    let quote_at = source
        .get(begin..end)
        .and_then(|text| text.iter().position(|byte| matches!(byte, b'"' | b'\'')))
        .map_or(0, |offset| offset + 1);
    let start = (begin + quote_at) as u32;
    Def {
        start,
        end: start + name.len() as u32,
    }
}

/// Record the first binding of every name `stmt` binds in the scope that holds it. Nested `def`
/// bodies are other scopes and are not entered; `loads` adds the names `load()` binds.
fn bind_stmt(scope: &mut Scope, stmt: &AstStmt, source: &[u8], loads: bool) {
    match &stmt.node {
        StmtP::Statements(stmts) => stmts.iter().for_each(|stmt| bind_stmt(scope, stmt, source, loads)),
        StmtP::If(_, body) => bind_stmt(scope, body, source, loads),
        StmtP::IfElse(_, branches) => {
            bind_stmt(scope, &branches.0, source, loads);
            bind_stmt(scope, &branches.1, source, loads);
        }
        StmtP::For(for_stmt) => {
            bind_target(scope, &for_stmt.var.node);
            bind_stmt(scope, &for_stmt.body, source, loads);
        }
        StmtP::Def(def) => bind(scope, &def.name.node.ident, def.name.span),
        StmtP::Assign(assign) => bind_target(scope, &assign.lhs.node),
        StmtP::AssignModify(target, _, _) => bind_target(scope, &target.node),
        StmtP::Load(load) if loads => {
            for binding in load_bindings(load, source) {
                scope.entry(binding.local).or_insert(binding.def);
            }
        }
        _ => {}
    }
}

fn bind_target(scope: &mut Scope, target: &AssignTarget) {
    match target {
        AssignTarget::Identifier(ident) => bind(scope, &ident.node.ident, ident.span),
        AssignTarget::Tuple(items) => items.iter().for_each(|item| bind_target(scope, &item.node)),
        AssignTarget::Index(_) | AssignTarget::Dot(..) => {}
    }
}

fn bind(scope: &mut Scope, name: &str, span: Span) {
    scope.entry(name.to_owned()).or_insert_with(|| Def::of(span));
}

/// The scopes in effect at a point of the tree and the edges found so far.
struct Walker {
    scopes: Vec<Scope>,
    /// The structs assigned at the top of the module.
    structs: AHashMap<String, structs::StructValue>,
    /// The names the module's `load()`s bind.
    loads: AHashMap<String, structs::LoadedName>,
    /// The imports that `load()`ed names' members (`paths.join`) stand for.
    member_imports: Vec<ImportEdge>,
    edges: Vec<ResolvedEdge>,
    depth: usize,
    overflowed: bool,
}

impl Walker {
    fn enter(&mut self) -> bool {
        if self.depth >= MAX_DEPTH {
            self.overflowed = true;
            return false;
        }
        self.depth += 1;
        true
    }

    fn stmt(&mut self, stmt: &AstStmt) {
        if !self.enter() {
            return;
        }
        match &stmt.node {
            StmtP::Break | StmtP::Continue | StmtP::Pass | StmtP::Load(_) => {}
            StmtP::Return(value) => value.iter().for_each(|value| self.expr(value)),
            StmtP::Expression(expr) => self.expr(expr),
            StmtP::Assign(assign) => {
                self.target(&assign.lhs.node);
                if let Some(ty) = &assign.ty {
                    self.expr(&ty.expr);
                }
                self.expr(&assign.rhs);
            }
            StmtP::AssignModify(target, _, value) => {
                match &target.node {
                    AssignTarget::Identifier(ident) => self.use_name(&ident.node.ident, ident.span),
                    other => self.target(other),
                }
                self.expr(value);
            }
            StmtP::Statements(stmts) => stmts.iter().for_each(|stmt| self.stmt(stmt)),
            StmtP::If(cond, body) => {
                self.expr(cond);
                self.stmt(body);
            }
            StmtP::IfElse(cond, branches) => {
                self.expr(cond);
                self.stmt(&branches.0);
                self.stmt(&branches.1);
            }
            StmtP::For(for_stmt) => {
                self.expr(&for_stmt.over);
                self.target(&for_stmt.var.node);
                self.stmt(&for_stmt.body);
            }
            StmtP::Def(def) => self.def(def),
        }
        self.depth -= 1;
    }

    fn def(&mut self, def: &DefP<AstNoPayload>) {
        self.parameter_exprs(def.params.iter().map(|param| &param.node));
        if let Some(return_type) = &def.return_type {
            self.expr(&return_type.expr);
        }
        let mut scope = Scope::default();
        for ident in def.params.iter().filter_map(|param| param.node.ident()) {
            bind(&mut scope, &ident.node.ident, ident.span);
        }
        bind_stmt(&mut scope, &def.body, &[], false);
        self.scopes.push(scope);
        self.stmt(&def.body);
        self.scopes.pop();
    }

    /// The defaults and annotations of parameters, evaluated in the enclosing scope.
    fn parameter_exprs<'a>(&mut self, params: impl Iterator<Item = &'a ParameterP<AstNoPayload>>) {
        for param in params {
            match param {
                ParameterP::Normal(_, ty, default) => {
                    ty.iter().for_each(|ty| self.expr(&ty.expr));
                    default.iter().for_each(|default| self.expr(default));
                }
                ParameterP::Args(_, ty) | ParameterP::KwArgs(_, ty) => ty.iter().for_each(|ty| self.expr(&ty.expr)),
                ParameterP::Slash | ParameterP::NoArgs => {}
            }
        }
    }

    /// The expressions inside an assignment target; a bare identifier there is a binding, not a use.
    fn target(&mut self, target: &AssignTarget) {
        match target {
            AssignTarget::Identifier(_) => {}
            AssignTarget::Tuple(items) => items.iter().for_each(|item| self.target(&item.node)),
            AssignTarget::Index(pair) => {
                self.expr(&pair.0);
                self.expr(&pair.1);
            }
            AssignTarget::Dot(base, _) => self.expr(base),
        }
    }

    fn expr(&mut self, expr: &AstExpr) {
        if !self.enter() {
            return;
        }
        match &expr.node {
            ExprP::Identifier(ident) => self.use_name(&ident.node.ident, ident.span),
            ExprP::Literal(_) => {}
            ExprP::Tuple(items) | ExprP::List(items) => items.iter().for_each(|item| self.expr(item)),
            ExprP::Dot(base, attr) => {
                self.expr(base);
                self.member(base, attr);
            }
            ExprP::Call(callee, call) => {
                self.expr(callee);
                call.args.iter().for_each(|arg| self.expr(arg.expr()));
            }
            ExprP::Index(pair) => {
                self.expr(&pair.0);
                self.expr(&pair.1);
            }
            ExprP::Index2(triple) => {
                self.expr(&triple.0);
                self.expr(&triple.1);
                self.expr(&triple.2);
            }
            ExprP::Slice(base, start, stop, step) => {
                self.expr(base);
                [start, stop, step]
                    .into_iter()
                    .flatten()
                    .for_each(|part| self.expr(part));
            }
            ExprP::Lambda(lambda) => {
                self.parameter_exprs(lambda.params.iter().map(|param| &param.node));
                let mut scope = Scope::default();
                for ident in lambda.params.iter().filter_map(|param| param.node.ident()) {
                    bind(&mut scope, &ident.node.ident, ident.span);
                }
                self.scopes.push(scope);
                self.expr(&lambda.body);
                self.scopes.pop();
            }
            ExprP::Not(inner) | ExprP::Minus(inner) | ExprP::Plus(inner) | ExprP::BitNot(inner) => self.expr(inner),
            ExprP::Op(left, _, right) => {
                self.expr(left);
                self.expr(right);
            }
            ExprP::If(parts) => {
                self.expr(&parts.0);
                self.expr(&parts.1);
                self.expr(&parts.2);
            }
            ExprP::Dict(pairs) => {
                for (key, value) in pairs {
                    self.expr(key);
                    self.expr(value);
                }
            }
            ExprP::ListComprehension(element, first, clauses) => self.comprehension(&[&**element], first, clauses),
            ExprP::DictComprehension(pair, first, clauses) => self.comprehension(&[&pair.0, &pair.1], first, clauses),
            ExprP::FString(fstring) => fstring.node.expressions.iter().for_each(|part| self.expr(part)),
        }
        self.depth -= 1;
    }

    /// A comprehension: the first iterable is evaluated outside the scope its loop variables bind.
    fn comprehension(&mut self, elements: &[&AstExpr], first: &ForClause, clauses: &[Clause]) {
        self.expr(&first.over);
        let mut scope = Scope::default();
        bind_target(&mut scope, &first.var.node);
        for clause in clauses {
            if let Clause::For(for_clause) = clause {
                bind_target(&mut scope, &for_clause.var.node);
            }
        }
        self.scopes.push(scope);
        self.target(&first.var.node);
        for clause in clauses {
            match clause {
                Clause::For(for_clause) => {
                    self.expr(&for_clause.over);
                    self.target(&for_clause.var.node);
                }
                Clause::If(cond) => self.expr(cond),
            }
        }
        elements.iter().for_each(|element| self.expr(element));
        self.scopes.pop();
    }

    /// Join a use of `name` to its binding in the innermost scope that has one. A name's own first
    /// binding (the target of `x += 1` when nothing binds `x` earlier) is no edge.
    fn use_name(&mut self, name: &str, span: Span) {
        let (use_start, use_end) = (span.begin().get(), span.end().get());
        let Some(def) = self.scopes.iter().rev().find_map(|scope| scope.get(name)) else {
            return;
        };
        if def.start != use_start {
            self.edges.push(ResolvedEdge {
                use_start,
                use_end,
                def_start: def.start,
                def_end: def.end,
            });
        }
    }
}

#[cfg(test)]
#[path = "starlark_facts_tests.rs"]
mod tests;
