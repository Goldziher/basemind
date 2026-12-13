//! Python imports, exports and star re-exports from ruff's parser (feature `code-intel-python`).
//!
//! The tree-sitter queries of [`super::stackgraph`] see only the statements that sit directly under
//! the module node, so a definition guarded by `if`, `try`/`except ImportError`, `with`, `for` or
//! `match` was invisible to the cross-file join and `from m import *` bound nothing. This pass walks
//! the module's statements with the same scoping a Python reader applies:
//!
//! - **Exports** are the names bound at module level, including under compound statements: `def`,
//!   `class`, assignment, annotated assignment with a value, `type` aliases, tuple-unpack, `for` and
//!   `with` targets. A name is exported once, at its first binding. Names bound only by an import are
//!   not exports; the join follows the import to the definition.
//! - **Imports** are every `import` and `from ... import` statement of the file at any depth, one
//!   edge per bound name, anchored at the local name's identifier.
//! - **Star re-exports** are the module-level `from m import *` statements, which forward every name
//!   of `m`. The join follows them through barrel `__init__.py` files.
//!
//! A file ruff cannot parse yields `None` and the caller keeps the tree-sitter facts.
//! `ruff_python_parser` is an internal component of ruff with no stable API; it moves with the other
//! ruff crates in one pinned set.

use ahash::AHashSet;
use ruff_python_ast::{Alias, ExceptHandler, Expr, Stmt, StmtImportFrom};
use ruff_python_parser::parse_module;

use super::model::{ExportEdge, FileResolvedRefs, ImportEdge, ReexportEdge};

/// Replace the import, export and re-export facts of `out` with those of the Python `source`.
/// Returns `false` and leaves `out` untouched when `source` is not valid UTF-8 or does not parse.
pub(crate) fn populate(source: &[u8], out: &mut FileResolvedRefs) -> bool {
    let Ok(text) = std::str::from_utf8(source) else {
        return false;
    };
    let Ok(parsed) = parse_module(text) else {
        return false;
    };
    let mut walk = Walk {
        text,
        facts: Facts::default(),
        exported: AHashSet::new(),
    };
    walk.block(&parsed.syntax().body, true);
    out.imports = walk.facts.imports;
    out.exports = walk.facts.exports;
    out.reexports = walk.facts.reexports;
    true
}

#[derive(Default)]
struct Facts {
    imports: Vec<ImportEdge>,
    exports: Vec<ExportEdge>,
    reexports: Vec<ReexportEdge>,
}

struct Walk<'a> {
    text: &'a str,
    facts: Facts,
    exported: AHashSet<String>,
}

impl Walk<'_> {
    /// Visit `body`; `module_level` is true while no `def` or `class` body encloses it.
    fn block(&mut self, body: &[Stmt], module_level: bool) {
        for stmt in body {
            self.stmt(stmt, module_level);
        }
    }

    fn stmt(&mut self, stmt: &Stmt, module_level: bool) {
        match stmt {
            Stmt::FunctionDef(def) => {
                self.export(module_level, def.name.id.as_str(), def.name.range.start().to_u32());
                self.block(&def.body, false);
            }
            Stmt::ClassDef(def) => {
                self.export(module_level, def.name.id.as_str(), def.name.range.start().to_u32());
                self.block(&def.body, false);
            }
            Stmt::Assign(assign) => {
                for target in &assign.targets {
                    self.bind(target, module_level);
                }
            }
            Stmt::AnnAssign(assign) if assign.value.is_some() => self.bind(&assign.target, module_level),
            Stmt::TypeAlias(alias) => self.bind(&alias.name, module_level),
            Stmt::For(stmt) => {
                self.bind(&stmt.target, module_level);
                self.block(&stmt.body, module_level);
                self.block(&stmt.orelse, module_level);
            }
            Stmt::While(stmt) => {
                self.block(&stmt.body, module_level);
                self.block(&stmt.orelse, module_level);
            }
            Stmt::If(stmt) => {
                self.block(&stmt.body, module_level);
                for clause in &stmt.elif_else_clauses {
                    self.block(&clause.body, module_level);
                }
            }
            Stmt::With(stmt) => {
                for item in &stmt.items {
                    if let Some(vars) = &item.optional_vars {
                        self.bind(vars, module_level);
                    }
                }
                self.block(&stmt.body, module_level);
            }
            Stmt::Match(stmt) => {
                for case in &stmt.cases {
                    self.block(&case.body, module_level);
                }
            }
            Stmt::Try(stmt) => {
                self.block(&stmt.body, module_level);
                for ExceptHandler::ExceptHandler(handler) in &stmt.handlers {
                    self.block(&handler.body, module_level);
                }
                self.block(&stmt.orelse, module_level);
                self.block(&stmt.finalbody, module_level);
            }
            Stmt::Import(stmt) => {
                for alias in &stmt.names {
                    self.import(alias);
                }
            }
            Stmt::ImportFrom(stmt) => self.import_from(stmt, module_level),
            _ => {}
        }
    }

    /// Export every name an assignment target binds: a name, or the names of a tuple, list or
    /// starred unpack. Attribute and subscript targets bind no name.
    fn bind(&mut self, target: &Expr, module_level: bool) {
        match target {
            Expr::Name(name) => self.export(module_level, name.id.as_str(), name.range.start().to_u32()),
            Expr::Tuple(tuple) => tuple.elts.iter().for_each(|elt| self.bind(elt, module_level)),
            Expr::List(list) => list.elts.iter().for_each(|elt| self.bind(elt, module_level)),
            Expr::Starred(starred) => self.bind(&starred.value, module_level),
            _ => {}
        }
    }

    fn export(&mut self, module_level: bool, name: &str, name_start: u32) {
        if module_level && self.exported.insert(name.to_string()) {
            self.facts.exports.push(ExportEdge {
                name: name.to_string(),
                name_start,
            });
        }
    }

    /// `import a.b.c` binds `a`; `import a.b.c as n` binds `n`. The specifier is the full dotted name.
    fn import(&mut self, alias: &Alias) {
        let (local, local_start) = match &alias.asname {
            Some(asname) => (asname.id.as_str(), asname.range.start().to_u32()),
            None => (
                alias.name.id.as_str().split('.').next().unwrap_or_default(),
                alias.name.range.start().to_u32(),
            ),
        };
        self.facts.imports.push(ImportEdge {
            local: local.to_string(),
            specifier: alias.name.id.to_string(),
            imported: None,
            is_type: false,
            local_start,
            module_only: false,
        });
    }

    /// `from m import a as b` binds `b`; `from m import *` re-exports every name of `m`. The
    /// specifier keeps its leading dots (`.impl`, `..pkg.mod`, `.`).
    fn import_from(&mut self, stmt: &StmtImportFrom, module_level: bool) {
        let specifier = format!(
            "{}{}",
            ".".repeat(stmt.level as usize),
            stmt.module.as_ref().map_or("", |module| module.id.as_str())
        );
        for alias in &stmt.names {
            if alias.name.id.as_str() == "*" {
                if module_level {
                    self.facts.reexports.push(ReexportEdge {
                        specifier: specifier.clone(),
                        specifier_start: self.specifier_start(stmt),
                        named: None,
                        is_type: false,
                    });
                }
                continue;
            }
            let bound = alias.asname.as_ref().unwrap_or(&alias.name);
            self.facts.imports.push(ImportEdge {
                local: bound.id.to_string(),
                specifier: specifier.clone(),
                imported: Some(alias.name.id.to_string()),
                is_type: false,
                local_start: bound.range.start().to_u32(),
                module_only: false,
            });
        }
    }

    /// The byte where the module specifier of `stmt` begins: its first leading dot, else the
    /// module name.
    fn specifier_start(&self, stmt: &StmtImportFrom) -> u32 {
        let statement_start = stmt.range.start().to_usize();
        let first_dot = self
            .text
            .get(statement_start..)
            .and_then(|rest| rest.find('.'))
            .map(|offset| (statement_start + offset) as u32);
        match (&stmt.module, stmt.level) {
            (Some(module), 0) => module.range.start().to_u32(),
            _ => first_dot.unwrap_or(statement_start as u32),
        }
    }
}

#[cfg(test)]
#[path = "python_facts_tests.rs"]
mod tests;
