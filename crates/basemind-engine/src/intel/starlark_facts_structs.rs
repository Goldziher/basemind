//! Members of `struct(...)` values: `s = struct(member = fn)` makes `s.member` a name of `fn`.
//!
//! A module-level `s = struct(a = f, b = g)` whose members are plain names binds:
//!
//! - in its own file, a use `s.a` to the definition of `f`;
//! - in a file that `load()`s `s`, a use `s.a` to the same definition, through an import named
//!   `s.a` that joins the `s.a` export of the defining file.
//!
//! A member whose value is anything but a name defined in the file (a lambda, a call, a loaded
//! name) binds nothing, and nor does a struct built with `**kwargs`.

use ahash::AHashMap;
use starlark_syntax::syntax::ast::{ArgumentP, AssignTarget, AstExpr, AstStmt, AstString, ExprP, StmtP};

use super::{Def, Scope, Walker};
use crate::intel::model::{ExportEdge, ImportEdge, ResolvedEdge};

/// The callee that builds a struct.
const STRUCT_CALL: &str = "struct";

/// A module-level `name = struct(member = value, ...)`.
pub(super) struct StructValue {
    /// The binding's identifier start, which is how a use of `name` is known to be this struct.
    pub(super) def_start: u32,
    /// `(member, value)` for each member whose value is a bare name.
    members: Vec<(String, String)>,
}

/// The structs assigned at the top of the module, by the name they are bound to.
pub(super) fn struct_values(root: &AstStmt) -> AHashMap<String, StructValue> {
    let statements = match &root.node {
        StmtP::Statements(stmts) => stmts.as_slice(),
        _ => std::slice::from_ref(root),
    };
    let mut found = AHashMap::new();
    for stmt in statements {
        let StmtP::Assign(assign) = &stmt.node else {
            continue;
        };
        let AssignTarget::Identifier(target) = &assign.lhs.node else {
            continue;
        };
        if let Some(members) = struct_members(&assign.rhs) {
            found.entry(target.node.ident.clone()).or_insert(StructValue {
                def_start: target.span.begin().get(),
                members,
            });
        }
    }
    found
}

fn struct_members(expr: &AstExpr) -> Option<Vec<(String, String)>> {
    let ExprP::Call(callee, call) = &expr.node else {
        return None;
    };
    matches!(&callee.node, ExprP::Identifier(ident) if ident.node.ident == STRUCT_CALL).then(|| {
        call.args
            .iter()
            .filter_map(|arg| match &arg.node {
                ArgumentP::Named(key, value) => match &value.node {
                    ExprP::Identifier(ident) => Some((key.node.clone(), ident.node.ident.clone())),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    })
}

/// The `s.member` names another file can bind through `load("...", "s")`: one per member of a public
/// struct whose value is a name defined in this file. `scope` holds the file's own
/// bindings (no loads).
pub(super) fn member_exports(structs: &AHashMap<String, StructValue>, scope: &Scope) -> Vec<ExportEdge> {
    structs
        .iter()
        .filter(|(name, value)| {
            !name.starts_with('_') && scope.get(*name).is_some_and(|def| def.start == value.def_start)
        })
        .flat_map(|(name, value)| {
            value.members.iter().filter_map(move |(member, target)| {
                (!member.starts_with('_')).then_some(())?;
                Some(ExportEdge {
                    name: format!("{name}.{member}"),
                    name_start: scope.get(target)?.start,
                })
            })
        })
        .collect()
}

/// A name `load()` binds, to follow a use of `name.member` to the file that defines it.
pub(super) struct LoadedName {
    pub(super) def: Def,
    pub(super) specifier: String,
    pub(super) imported: String,
}

impl Walker {
    /// Bind the use `base.attr` when `base` is a struct of this file or a loaded name.
    pub(super) fn member(&mut self, base: &AstExpr, attr: &AstString) {
        let ExprP::Identifier(ident) = &base.node else {
            return;
        };
        let name = ident.node.ident.as_str();
        let Some(base_def) = self.scopes.iter().rev().find_map(|scope| scope.get(name)).copied() else {
            return;
        };
        let (start, end) = (attr.span.begin().get(), attr.span.end().get());
        if let Some(def) = self.struct_member(name, base_def, &attr.node) {
            self.edges.push(ResolvedEdge {
                use_start: start,
                use_end: end,
                def_start: def.start,
                def_end: def.end,
            });
        } else if let Some(loaded) = self.loads.get(name).filter(|loaded| loaded.def.start == base_def.start) {
            self.member_imports.push(ImportEdge {
                local: format!("{name}.{}", attr.node),
                specifier: loaded.specifier.clone(),
                imported: Some(format!("{}.{}", loaded.imported, attr.node)),
                is_type: false,
                local_start: start,
                module_only: false,
            });
            self.edges.push(ResolvedEdge {
                use_start: start,
                use_end: end,
                def_start: start,
                def_end: end,
            });
        }
    }

    /// The definition of the value of member `member` of the struct `name` bound at `base_def`.
    fn struct_member(&self, name: &str, base_def: Def, member: &str) -> Option<Def> {
        let value = self
            .structs
            .get(name)
            .filter(|value| value.def_start == base_def.start)?;
        let (_, target) = value.members.iter().find(|(key, _)| key == member)?;
        let def = *self.scopes.first()?.get(target)?;
        (!self.loads.values().any(|loaded| loaded.def.start == def.start)).then_some(def)
    }
}
