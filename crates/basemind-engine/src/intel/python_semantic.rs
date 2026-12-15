//! Python scopes, bindings and name resolution from ruff's semantic model (feature `code-intel-python`).
//!
//! `ruff_python_semantic` is the data model of ruff's linter: scopes, bindings with a kind, and the
//! name resolution rules of Python (class scopes seen only by their own body, comprehension scopes,
//! `global` and `nonlocal`, deletion and exception unbinding). Ruff builds it inside its checker,
//! which is not a library, so [`Checker`] drives the model the same way: statements in source
//! order, function and lambda bodies after the module has been walked, so a body sees every binding
//! of the enclosing scopes.
//!
//! The one pass yields everything the Python facts need:
//!
//! - **Exports** are the module-scope bindings made by a definition or an assignment, at the first
//!   such binding of each name. Imports, bare annotations and exception names are not exports; the
//!   cross-file join follows an import to its definition.
//! - **Imports** are every `import` and `from ... import` statement at any depth, one edge per bound
//!   name, anchored at the identifier the statement binds.
//! - **Re-exports**: a module-level `from m import *` is a star re-export, and a module-scope
//!   `from m import y` listed in `__all__`, or written `from m import y as y`, is a named one.
//! - **Intra-file edges** (when asked for): each `Load` of a name resolved by the model to a binding
//!   of the file, from the use to the identifier that bound the name.
//!
//! `__all__` is read as ruff reads it: a module-level assignment, annotated assignment or `+=` of a
//! list, tuple, or `list(...)`/`tuple(...)` of them, joined with `+`. `__all__.extend(...)` and
//! comprehensions are not followed.
//!
//! String annotations, `from __future__ import annotations` forward references and names bound by a
//! star import are not resolved, and a `global` name assigned in a function binds to the module's
//! binding of that name when it has one. The ruff crates are internal components with no stable API;
//! they move with the other ruff crates in one pinned set.

use std::path::Path;

use ahash::{AHashMap, AHashSet};
use ruff_python_ast::helpers::collect_import_from_member;
use ruff_python_ast::name::QualifiedName;
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{
    self as ast, Alias, AnyParameterRef, Comprehension, ExceptHandler, Expr, ExprContext, ExprLambda, Identifier,
    Parameters, Pattern, PySourceType, PythonVersion, Stmt, StmtClassDef, StmtFunctionDef, StmtImportFrom, TypeParam,
    TypeParams,
};
use ruff_python_semantic::{
    BindingFlags, BindingId, BindingKind, FromImport, GeneratorKind, Import, Module, ModuleKind, ModuleSource,
    ReadResult, ScopeId, ScopeKind, SemanticModel, Snapshot, SubmoduleImport,
};
use ruff_text_size::{Ranged, TextRange};

use super::model::{ExportEdge, ImportEdge, NamedReexport, ReexportEdge, ResolvedEdge};

/// The path the semantic model is told the module has: it only reads the extension.
const MODULE_PATH: &str = "module.py";

/// What one pass over a module found.
pub(crate) struct Analysis {
    /// Use-to-definition edges inside the file, sorted by use; empty unless names were resolved.
    pub intra: Vec<ResolvedEdge>,
    pub imports: Vec<ImportEdge>,
    pub exports: Vec<ExportEdge>,
    pub reexports: Vec<ReexportEdge>,
}

/// Walk `body`, the statements of the module whose source is `text`. `resolve_names` also resolves
/// every name use to its binding, which the facts of the stack-graph mode do not need.
pub(crate) fn analyze<'a>(text: &'a str, body: &'a [Stmt], resolve_names: bool) -> Analysis {
    let path = Path::new(MODULE_PATH);
    let module = Module {
        kind: ModuleKind::Module,
        source: ModuleSource::File(path),
        python_ast: body,
        name: None,
    };
    let semantic = SemanticModel::new(&[], &[], PythonVersion::latest(), PySourceType::Python, path, module);
    let mut checker = Checker {
        text,
        module_body: body,
        semantic,
        resolve_names,
        deferred: Vec::new(),
        edges: Vec::new(),
        imports: Vec::new(),
        star_reexports: Vec::new(),
        from_imports: AHashMap::new(),
        dunder_all: AHashSet::new(),
    };
    checker.visit_body(body);
    checker.run_deferred();
    checker.finish()
}

/// A function or lambda body, walked once the enclosing scopes hold all their bindings.
#[derive(Clone, Copy)]
enum Deferred<'a> {
    Function(&'a StmtFunctionDef, Snapshot),
    Lambda(&'a ExprLambda, Snapshot),
}

/// The module and name a `from` import binds, kept to write a named re-export.
struct FromBinding {
    specifier: String,
    specifier_start: u32,
    imported: String,
    explicit: bool,
}

struct Checker<'a> {
    text: &'a str,
    module_body: &'a [Stmt],
    semantic: SemanticModel<'a>,
    resolve_names: bool,
    deferred: Vec<Deferred<'a>>,
    edges: Vec<ResolvedEdge>,
    imports: Vec<ImportEdge>,
    star_reexports: Vec<ReexportEdge>,
    from_imports: AHashMap<BindingId, FromBinding>,
    dunder_all: AHashSet<&'a str>,
}

impl<'a> Checker<'a> {
    fn run_deferred(&mut self) {
        let mut next = 0;
        while let Some(&item) = self.deferred.get(next) {
            next += 1;
            match item {
                Deferred::Function(def, snapshot) => {
                    self.semantic.restore(snapshot);
                    self.bind_parameters(&def.parameters);
                    self.visit_body(&def.body);
                }
                Deferred::Lambda(lambda, snapshot) => {
                    self.semantic.restore(snapshot);
                    if let Some(parameters) = &lambda.parameters {
                        self.bind_parameters(parameters);
                    }
                    self.visit_expr(&lambda.body);
                }
            }
        }
    }

    fn finish(self) -> Analysis {
        let exports = self.exports();
        let mut reexports = self.named_reexports();
        reexports.extend(self.star_reexports);
        reexports.sort_by_key(|reexport| reexport.specifier_start);
        let mut imports = self.imports;
        imports.sort_by_key(|import| import.local_start);
        let mut intra = self.edges;
        intra.sort_by_key(|edge| edge.use_start);
        Analysis {
            intra,
            imports,
            exports,
            reexports,
        }
    }

    /// The module-scope bindings made by a definition or an assignment, each name at its first one.
    fn exports(&self) -> Vec<ExportEdge> {
        let global = self.semantic.global_scope();
        let mut exports: Vec<ExportEdge> = global
            .bindings()
            .filter_map(|(name, _)| {
                let first = global
                    .get_all(name)
                    .filter(|&id| is_definition(&self.semantic.binding(id).kind))
                    .last()?;
                Some(ExportEdge {
                    name: name.to_string(),
                    name_start: self.semantic.binding(first).range.start().to_u32(),
                })
            })
            .collect();
        exports.sort_by_key(|export| export.name_start);
        exports
    }

    /// The `from` imports of the module scope that the module re-exports by name. Every binding of a
    /// name counts, not only the last, so the alternatives of `try: from .fast import f` /
    /// `except ImportError: from .slow import f` stay available to the cross-file join, which takes
    /// the first that reaches a definition.
    fn named_reexports(&self) -> Vec<ReexportEdge> {
        let global = self.semantic.global_scope();
        global
            .bindings()
            .flat_map(|(name, _)| global.get_all(name).map(move |id| (name, id)))
            .filter_map(|(name, id)| {
                let from = self.from_imports.get(&id)?;
                if !from.explicit && !self.dunder_all.contains(name) {
                    return None;
                }
                Some(ReexportEdge {
                    specifier: from.specifier.clone(),
                    specifier_start: from.specifier_start,
                    named: Some(NamedReexport {
                        exported: name.to_string(),
                        imported: from.imported.clone(),
                    }),
                    is_type: false,
                })
            })
            .collect()
    }

    fn at_module_level(&self) -> bool {
        self.semantic.scope_id.is_global()
    }

    /// Bind `name` in the current scope. A name the scope declared `global` or `nonlocal` keeps the
    /// outer binding, which is returned instead of a new one, unless the new binding unbinds the
    /// name: a deletion or the end of an exception handler leaves later reads without a definition.
    fn bind(&mut self, name: &'a str, range: TextRange, kind: BindingKind<'a>, flags: BindingFlags) -> BindingId {
        if let Some(existing) = self.semantic.current_scope().get(name)
            && matches!(
                self.semantic.binding(existing).kind,
                BindingKind::Global(Some(_)) | BindingKind::Nonlocal(..)
            )
            && !matches!(kind, BindingKind::Deletion | BindingKind::UnboundException(_))
        {
            return existing;
        }
        let id = self.semantic.push_binding(name, range, kind, flags);
        self.semantic.current_scope_mut().add(name, id);
        id
    }

    fn bind_identifier(&mut self, identifier: &'a Identifier, kind: BindingKind<'a>) {
        self.bind(identifier.id.as_str(), identifier.range, kind, BindingFlags::empty());
    }

    fn bind_parameters(&mut self, parameters: &'a Parameters) {
        for parameter in parameters.iter().map(AnyParameterRef::as_parameter) {
            self.bind_identifier(&parameter.name, BindingKind::Argument);
        }
    }

    fn load(&mut self, name: &'a ast::ExprName) {
        if !self.resolve_names {
            return;
        }
        let ReadResult::Resolved(id) = self.semantic.resolve_load(name) else {
            return;
        };
        let binding = self.semantic.binding(id);
        if binding.kind.is_builtin() || binding.range.is_empty() {
            return;
        }
        self.edges.push(ResolvedEdge {
            use_start: name.range.start().to_u32(),
            use_end: name.range.end().to_u32(),
            def_start: binding.range.start().to_u32(),
            def_end: binding.range.end().to_u32(),
        });
    }

    fn name(&mut self, name: &'a ast::ExprName) {
        match name.ctx {
            ExprContext::Load => self.load(name),
            ExprContext::Store => {
                self.bind(
                    name.id.as_str(),
                    name.range,
                    BindingKind::Assignment,
                    BindingFlags::empty(),
                );
            }
            ExprContext::Del => {
                self.bind(
                    name.id.as_str(),
                    name.range,
                    BindingKind::Deletion,
                    BindingFlags::empty(),
                );
            }
            ExprContext::Invalid => {}
        }
    }

    /// `(name := value)` binds in the nearest scope that is not a comprehension.
    fn named(&mut self, named: &'a ast::ExprNamed) {
        self.visit_expr(&named.value);
        let Expr::Name(target) = named.target.as_ref() else {
            return;
        };
        let target_scope = self
            .semantic
            .scopes
            .ancestor_ids(self.semantic.scope_id)
            .find(|&id| !self.semantic.scopes[id].kind.is_generator())
            .unwrap_or_else(ScopeId::global);
        let current = std::mem::replace(&mut self.semantic.scope_id, target_scope);
        self.bind(
            target.id.as_str(),
            target.range,
            BindingKind::NamedExprAssignment,
            BindingFlags::empty(),
        );
        self.semantic.scope_id = current;
    }

    /// Walk a comprehension: the first iterable is evaluated in the enclosing scope, the rest in a
    /// scope of their own that `element` also sees.
    fn comprehension(&mut self, kind: GeneratorKind, generators: &'a [Comprehension], element: impl FnOnce(&mut Self)) {
        let Some((first, rest)) = generators.split_first() else {
            return element(self);
        };
        self.visit_expr(&first.iter);
        let is_async = generators.iter().any(|generator| generator.is_async);
        self.semantic.push_scope(ScopeKind::Generator { kind, is_async });
        self.visit_expr(&first.target);
        first.ifs.iter().for_each(|condition| self.visit_expr(condition));
        for generator in rest {
            self.visit_expr(&generator.iter);
            self.visit_expr(&generator.target);
            generator.ifs.iter().for_each(|condition| self.visit_expr(condition));
        }
        element(self);
        self.semantic.pop_scope();
    }

    fn lambda(&mut self, lambda: &'a ExprLambda) {
        if let Some(parameters) = &lambda.parameters {
            self.visit_parameters(parameters);
        }
        self.semantic.push_scope(ScopeKind::Lambda(lambda));
        let snapshot = self.semantic.snapshot();
        self.semantic.pop_scope();
        self.deferred.push(Deferred::Lambda(lambda, snapshot));
    }

    /// Run `body` inside the annotation scope of `type_params` (PEP 695), or directly without them.
    fn type_scope<R>(&mut self, type_params: Option<&'a TypeParams>, body: impl FnOnce(&mut Self) -> R) -> R {
        let Some(type_params) = type_params else {
            return body(self);
        };
        self.semantic.push_scope(ScopeKind::Type);
        for type_param in &type_params.type_params {
            let name = match type_param {
                TypeParam::TypeVar(param) => &param.name,
                TypeParam::TypeVarTuple(param) => &param.name,
                TypeParam::ParamSpec(param) => &param.name,
            };
            self.bind_identifier(name, BindingKind::TypeParam);
            visitor::walk_type_param(self, type_param);
        }
        let result = body(self);
        self.semantic.pop_scope();
        result
    }

    fn function_def(&mut self, def: &'a StmtFunctionDef) {
        def.decorator_list
            .iter()
            .for_each(|decorator| self.visit_decorator(decorator));
        let scope_id = self.type_scope(def.type_params.as_deref(), |this| {
            this.visit_parameters(&def.parameters);
            if let Some(returns) = &def.returns {
                this.visit_annotation(returns);
            }
            this.semantic.push_scope(ScopeKind::Function(def));
            let scope_id = this.semantic.scope_id;
            let snapshot = this.semantic.snapshot();
            this.semantic.pop_scope();
            this.deferred.push(Deferred::Function(def, snapshot));
            scope_id
        });
        self.bind_identifier(&def.name, BindingKind::FunctionDefinition(scope_id));
    }

    fn class_def(&mut self, def: &'a StmtClassDef) {
        def.decorator_list
            .iter()
            .for_each(|decorator| self.visit_decorator(decorator));
        let scope_id = self.type_scope(def.type_params.as_deref(), |this| {
            if let Some(arguments) = &def.arguments {
                this.visit_arguments(arguments);
            }
            this.semantic.push_scope(ScopeKind::Class(def));
            let scope_id = this.semantic.scope_id;
            this.visit_body(&def.body);
            this.semantic.pop_scope();
            scope_id
        });
        self.bind_identifier(&def.name, BindingKind::ClassDefinition(scope_id));
    }

    fn ann_assign(&mut self, assign: &'a ast::StmtAnnAssign) {
        if let Some(value) = &assign.value {
            self.visit_expr(value);
        }
        self.visit_annotation(&assign.annotation);
        match assign.target.as_ref() {
            Expr::Name(name) => {
                let kind = if assign.value.is_some() {
                    BindingKind::Assignment
                } else if self.has_live_binding(name.id.as_str()) {
                    return;
                } else {
                    BindingKind::Annotation
                };
                self.bind(name.id.as_str(), name.range, kind, BindingFlags::empty());
            }
            target => self.visit_expr(target),
        }
    }

    /// Whether the current scope holds a binding of `name` that still has a value: a bare
    /// annotation leaves it in place.
    fn has_live_binding(&self, name: &str) -> bool {
        self.semantic.current_scope().get(name).is_some_and(|id| {
            !matches!(
                self.semantic.binding(id).kind,
                BindingKind::Annotation | BindingKind::Deletion | BindingKind::UnboundException(_)
            )
        })
    }

    /// `x += v` reads `x`, evaluates `v`, then binds `x`.
    fn aug_assign(&mut self, assign: &'a ast::StmtAugAssign) {
        match assign.target.as_ref() {
            Expr::Name(name) => {
                self.load(name);
                self.visit_expr(&assign.value);
                self.bind(
                    name.id.as_str(),
                    name.range,
                    BindingKind::Assignment,
                    BindingFlags::empty(),
                );
            }
            target => {
                self.visit_expr(&assign.value);
                self.visit_expr(target);
            }
        }
    }

    /// `type A[T] = v`: `A` binds in the enclosing scope, `v` sees `T` through the annotation scope.
    fn type_alias(&mut self, alias: &'a ast::StmtTypeAlias) {
        self.visit_expr(&alias.name);
        self.type_scope(alias.type_params.as_deref(), |this| this.visit_expr(&alias.value));
    }

    fn global(&mut self, names: &'a [Identifier]) {
        if self.at_module_level() {
            return;
        }
        for name in names {
            let outer = self.semantic.global_scope().get(name.id.as_str());
            self.declare(name, BindingKind::Global(outer), BindingFlags::GLOBAL);
        }
    }

    fn nonlocal(&mut self, names: &'a [Identifier]) {
        for name in names {
            let outer = self
                .semantic
                .scopes
                .ancestor_ids(self.semantic.scope_id)
                .skip(1)
                .filter(|&id| !id.is_global() && !self.semantic.scopes[id].kind.is_class())
                .find_map(|id| Some((self.semantic.scopes[id].get(name.id.as_str())?, id)));
            if let Some((binding, scope)) = outer {
                self.declare(name, BindingKind::Nonlocal(binding, scope), BindingFlags::NONLOCAL);
            }
        }
    }

    fn declare(&mut self, name: &'a Identifier, kind: BindingKind<'a>, flags: BindingFlags) {
        let id = self.semantic.push_binding(name.id.as_str(), name.range, kind, flags);
        self.semantic.current_scope_mut().add(name.id.as_str(), id);
    }

    /// `import a.b.c` binds `a`; `import a.b.c as n` binds `n`. The specifier is the full dotted name.
    fn import(&mut self, alias: &'a Alias) {
        let dotted = alias.name.id.as_str();
        let qualified_name = Box::new(QualifiedName::user_defined(dotted));
        let (local, range, kind, flags) = match &alias.asname {
            Some(asname) => {
                let flags = if asname.id == alias.name.id {
                    BindingFlags::ALIAS | BindingFlags::EXPLICIT_EXPORT
                } else {
                    BindingFlags::ALIAS
                };
                (
                    asname.id.as_str(),
                    asname.range,
                    BindingKind::Import(Import { qualified_name }),
                    flags,
                )
            }
            None if dotted.contains('.') => (
                dotted.split('.').next().unwrap_or_default(),
                alias.name.range,
                BindingKind::SubmoduleImport(SubmoduleImport { qualified_name }),
                BindingFlags::empty(),
            ),
            None => (
                dotted,
                alias.name.range,
                BindingKind::Import(Import { qualified_name }),
                BindingFlags::empty(),
            ),
        };
        self.bind(local, range, kind, flags | BindingFlags::EXTERNAL);
        self.imports.push(ImportEdge {
            local: local.to_string(),
            specifier: dotted.to_string(),
            imported: None,
            is_type: false,
            local_start: range.start().to_u32(),
            module_only: false,
        });
    }

    /// `from m import a as b` binds `b`; `from m import *` re-exports every name of `m`. The
    /// specifier keeps its leading dots (`.impl`, `..pkg.mod`, `.`).
    fn import_from(&mut self, stmt: &'a StmtImportFrom) {
        let module = stmt.module.as_ref().map(|module| module.id.as_str());
        let specifier = format!("{}{}", ".".repeat(stmt.level as usize), module.unwrap_or_default());
        let specifier_start = self.specifier_start(stmt);
        for alias in &stmt.names {
            if alias.name.id.as_str() == "*" {
                if self.at_module_level() {
                    self.star_reexports.push(ReexportEdge {
                        specifier: specifier.clone(),
                        specifier_start,
                        named: None,
                        is_type: false,
                    });
                }
                continue;
            }
            let bound = alias.asname.as_ref().unwrap_or(&alias.name);
            let explicit = alias.asname.as_ref().is_some_and(|asname| asname.id == alias.name.id);
            let qualified_name = Box::new(collect_import_from_member(stmt.level, module, alias.name.id.as_str()));
            let flags = if explicit {
                BindingFlags::ALIAS | BindingFlags::EXPLICIT_EXPORT
            } else {
                BindingFlags::empty()
            };
            let id = self.bind(
                bound.id.as_str(),
                bound.range,
                BindingKind::FromImport(FromImport { qualified_name }),
                flags | BindingFlags::EXTERNAL,
            );
            if self.at_module_level() {
                self.from_imports.insert(
                    id,
                    FromBinding {
                        specifier: specifier.clone(),
                        specifier_start,
                        imported: alias.name.id.to_string(),
                        explicit,
                    },
                );
            }
            self.imports.push(ImportEdge {
                local: bound.id.to_string(),
                specifier: specifier.clone(),
                imported: Some(alias.name.id.to_string()),
                is_type: false,
                local_start: bound.range.start().to_u32(),
                module_only: false,
            });
        }
    }

    /// The byte where the module specifier of `stmt` begins: the module name of an absolute import,
    /// else the first leading dot of the statement.
    fn specifier_start(&self, stmt: &StmtImportFrom) -> u32 {
        if let (Some(module), 0) = (&stmt.module, stmt.level) {
            return module.range.start().to_u32();
        }
        let start = stmt.range.start().to_usize();
        let statement = self.text.get(start..stmt.range.end().to_usize()).unwrap_or_default();
        statement.find('.').map_or(start, |offset| start + offset) as u32
    }

    /// Whether `stmt` is a top-level assignment of a value to `__all__`, which replaces the names an
    /// earlier one listed. `+=` accumulates, a bare annotation changes nothing, and an assignment under
    /// a branch may not run, so it adds to the names.
    fn replaces_dunder_all(&self, stmt: &Stmt) -> bool {
        let assigns_value = match stmt {
            Stmt::Assign(_) => true,
            Stmt::AnnAssign(assign) => assign.value.is_some(),
            _ => false,
        };
        assigns_value && self.is_top_level(stmt)
    }

    /// Whether `stmt` is one of the module's own statements: a binary search by start offset, since
    /// the body is in source order.
    fn is_top_level(&self, stmt: &Stmt) -> bool {
        self.module_body
            .binary_search_by_key(&stmt.range().start(), |top| top.range().start())
            .is_ok_and(|index| std::ptr::eq(&self.module_body[index], stmt))
    }

    /// Record the names a module-level `__all__` assignment lists.
    fn collect_dunder_all(&mut self, stmt: &'a Stmt) {
        if !self.at_module_level() || !assigns_dunder_all(stmt) {
            return;
        }
        if self.replaces_dunder_all(stmt) {
            self.dunder_all.clear();
        }
        let (names, _flags) = self.semantic.extract_dunder_all_names(stmt);
        self.dunder_all.extend(names.iter().map(|name| name.name()));
    }
}

impl<'a> Visitor<'a> for Checker<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        self.collect_dunder_all(stmt);
        match stmt {
            Stmt::FunctionDef(def) => self.function_def(def),
            Stmt::ClassDef(def) => self.class_def(def),
            Stmt::AnnAssign(assign) => self.ann_assign(assign),
            Stmt::AugAssign(assign) => self.aug_assign(assign),
            Stmt::TypeAlias(alias) => self.type_alias(alias),
            Stmt::Global(global) => self.global(&global.names),
            Stmt::Nonlocal(nonlocal) => self.nonlocal(&nonlocal.names),
            Stmt::Import(import) => import.names.iter().for_each(|alias| self.import(alias)),
            Stmt::ImportFrom(import) => self.import_from(import),
            _ => visitor::walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) => self.name(name),
            Expr::Named(named) => self.named(named),
            Expr::Lambda(lambda) => self.lambda(lambda),
            Expr::ListComp(comp) => {
                self.comprehension(GeneratorKind::ListComprehension, &comp.generators, |this| {
                    this.visit_expr(&comp.elt);
                });
            }
            Expr::SetComp(comp) => {
                self.comprehension(GeneratorKind::SetComprehension, &comp.generators, |this| {
                    this.visit_expr(&comp.elt);
                });
            }
            Expr::Generator(comp) => {
                self.comprehension(GeneratorKind::Generator, &comp.generators, |this| {
                    this.visit_expr(&comp.elt);
                });
            }
            Expr::DictComp(comp) => {
                self.comprehension(GeneratorKind::DictComprehension, &comp.generators, |this| {
                    if let Some(key) = &comp.key {
                        this.visit_expr(key);
                    }
                    this.visit_expr(&comp.value);
                });
            }
            _ => visitor::walk_expr(self, expr),
        }
    }

    fn visit_except_handler(&mut self, handler: &'a ExceptHandler) {
        let ExceptHandler::ExceptHandler(handler) = handler;
        if let Some(type_) = &handler.type_ {
            self.visit_expr(type_);
        }
        let Some(name) = &handler.name else {
            self.visit_body(&handler.body);
            return;
        };
        let shadowed = self.semantic.current_scope().get(name.id.as_str());
        self.bind_identifier(name, BindingKind::BoundException);
        self.visit_body(&handler.body);
        self.bind_identifier(name, BindingKind::UnboundException(shadowed));
    }

    fn visit_pattern(&mut self, pattern: &'a Pattern) {
        let bound = match pattern {
            Pattern::MatchAs(pattern) => pattern.name.as_ref(),
            Pattern::MatchStar(pattern) => pattern.name.as_ref(),
            Pattern::MatchMapping(pattern) => pattern.rest.as_ref(),
            _ => None,
        };
        visitor::walk_pattern(self, pattern);
        if let Some(name) = bound {
            self.bind_identifier(name, BindingKind::Assignment);
        }
    }
}

/// Whether `stmt` assigns the module's `__all__`: `__all__ = ...`, `__all__: T = ...` or `__all__ += ...`.
fn assigns_dunder_all(stmt: &Stmt) -> bool {
    let is_all = |target: &Expr| matches!(target, Expr::Name(name) if name.id.as_str() == "__all__");
    match stmt {
        Stmt::Assign(assign) => assign.targets.iter().any(is_all),
        Stmt::AnnAssign(assign) => is_all(&assign.target),
        Stmt::AugAssign(assign) => is_all(&assign.target),
        _ => false,
    }
}

/// Whether a binding of this kind is a definition of its name, not an import or an unbinding.
fn is_definition(kind: &BindingKind<'_>) -> bool {
    matches!(
        kind,
        BindingKind::Assignment
            | BindingKind::NamedExprAssignment
            | BindingKind::ClassDefinition(_)
            | BindingKind::FunctionDefinition(_)
    )
}

#[cfg(test)]
#[path = "python_semantic_tests.rs"]
mod tests;
