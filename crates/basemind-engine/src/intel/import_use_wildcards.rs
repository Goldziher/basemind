//! The wildcard imports of Kotlin (`import a.b.*`) and Rust (`use a::b::*;`).
//!
//! A wildcard binds no name. Kotlin records it as a [`crate::intel::model::ImportEdge::module_only`]
//! import of the package; Rust records it in `stackgraph_rust.rs` as a module-only import of the module
//! path as `use` writes it. Both then record the uses no definition of the file binds (see
//! [`crate::intel::import_use_facts::record_unbound_uses`]), so the module-wide join
//! ([`crate::intel::module_import_join::bind_module_wide`]) can bind a name to its one top-level
//! declaration in the files of the package or module.
//!
//! This module holds what is specific to the two grammars: the Kotlin import reader and the rules that
//! tell a use of a name from a declaration, a binding pattern or a qualified path.

use crate::intel::import_use_facts::{push_module_only, record_unbound_uses};
use crate::intel::model::FileResolvedRefs;
use crate::intel::module_namespaces::kotlin_specifiers;

/// Record the wildcard imports of a Kotlin file as module-only imports of their package and the uses
/// no definition binds. The file's in-file edges (`out.intra`) must already be filled.
pub(crate) fn populate_kotlin(source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_header" {
            let raw = node.utf8_text(source).unwrap_or_default();
            for (parts, names_declaration) in kotlin_specifiers(raw) {
                if !names_declaration {
                    push_module_only(Some(parts.join(".")), node, out);
                }
            }
            continue;
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    out.imports.sort_by_key(|import| import.local_start);
    record_unbound_uses("kotlin", source, root, out);
}

/// The Kotlin declaration kinds whose first identifier child is the name they declare.
const KOTLIN_DECLARATIONS: [&str; 10] = [
    "function_declaration",
    "class_declaration",
    "object_declaration",
    "type_alias",
    "enum_entry",
    "type_parameter",
    "catch_block",
    "parameter",
    "class_parameter",
    "variable_declaration",
];

/// Whether the Kotlin identifier `node` is no use of an imported name: the member of an access
/// (`a.Name`), the last part of a qualified type (`pkg.Name`), a declared name or the name of a named
/// argument (`f(name = 1)`).
pub(crate) fn kotlin_member_or_declaration(node: tree_sitter::Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        "navigation_suffix" => true,
        "simple_user_type" => parent.prev_sibling().is_some(),
        "value_argument" => {
            is_first_identifier(parent, node) && node.next_sibling().is_some_and(|next| next.kind() == "=")
        }
        kind if KOTLIN_DECLARATIONS.contains(&kind) => is_first_identifier(parent, node),
        _ => false,
    }
}

/// Whether `node` is the first identifier among the direct children of `parent`.
fn is_first_identifier(parent: tree_sitter::Node<'_>, node: tree_sitter::Node<'_>) -> bool {
    let mut cursor = parent.walk();
    parent
        .children(&mut cursor)
        .find(|child| matches!(child.kind(), "simple_identifier" | "type_identifier"))
        == Some(node)
}

/// The Rust node kinds that declare the name in their `name` field, which a use of the name is not.
/// A struct expression (`Name { .. }`) and a scoped path name their type or last segment there too,
/// and are handled apart.
fn names_declaration(kind: &str) -> bool {
    !matches!(
        kind,
        "struct_expression" | "scoped_identifier" | "scoped_type_identifier"
    )
}

/// Whether the Rust identifier `node` is no use of an imported name: the last segment of a qualified
/// path (`other::Name`), the field of an access, a declared name or a name a pattern binds.
pub(crate) fn rust_member_or_declaration(node: tree_sitter::Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    let kind = parent.kind();
    let is_field = |field: &str| parent.child_by_field_name(field) == Some(node);
    match kind {
        "scoped_identifier" | "scoped_type_identifier" => is_field("name"),
        "field_expression" => is_field("field"),
        "let_declaration" | "parameter" | "for_expression" | "let_condition" => is_field("pattern"),
        "constrained_type_parameter" => is_field("left"),
        "closure_parameters" => true,
        "tuple_struct_pattern" | "struct_pattern" => !is_field("type"),
        _ if kind.ends_with("_pattern") => true,
        _ if names_declaration(kind) => is_field("name"),
        _ => false,
    }
}

#[cfg(test)]
#[path = "import_use_wildcards_tests.rs"]
mod tests;
