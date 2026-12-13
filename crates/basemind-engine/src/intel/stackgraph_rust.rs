//! Rust declarations and `use` imports read from the parse tree.
//!
//! The stack-graph rules (`tsg/rust.tsg`) bind a name to a declaration of the same file. The facts
//! recorded here are what the cross-file side reads:
//!
//! - **Exports** are the items of the file's top level: `fn`, `struct`, `enum`, `union`, `trait`,
//!   `type`, `const`, `static`, `mod` and `macro_rules!`, each anchored on the name the rules define.
//!   A path `crate::m::Name` names an item whatever its visibility, so every item is exported, not
//!   only the `pub` ones.
//! - **Imports** are the names the `use` declarations of the whole file bind, each anchored on the
//!   byte the rules define as the binding (the last segment, or the alias). The specifier is the
//!   full path of the imported item (`a::b::C`) and `imported` its last segment. A glob binds no
//!   name and is a module-only import of the module it names. `self`, `super` and `crate` stay in
//!   the path as written, for the module resolver (`module_rust.rs`) to map onto files.

use tree_sitter::Node;

use crate::intel::model::{ExportEdge, FileResolvedRefs, ImportEdge};

/// The item kinds of the top level whose `name` is an export.
const EXPORTED_ITEMS: &[&str] = &[
    "function_item",
    "struct_item",
    "enum_item",
    "union_item",
    "trait_item",
    "type_item",
    "const_item",
    "static_item",
    "mod_item",
    "macro_definition",
];

/// The path separator of Rust paths.
const SEPARATOR: &str = "::";

/// Fill the exports and the imports of `out` from the parse tree.
pub(super) fn facts(source: &[u8], root: Node<'_>, out: &mut FileResolvedRefs) {
    out.exports.extend(exports(source, root));
    out.imports.extend(imports(source, root));
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    node.utf8_text(source).ok()
}

/// The text of a path with the whitespace a source may break it with removed.
fn path_text(node: Node<'_>, source: &[u8]) -> Option<String> {
    text(node, source).map(|path| path.split_whitespace().collect())
}

fn join(prefix: &str, segment: &str) -> String {
    if prefix.is_empty() {
        segment.to_string()
    } else if segment.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}{SEPARATOR}{segment}")
    }
}

fn last_segment(path: &str) -> &str {
    path.rsplit(SEPARATOR).next().unwrap_or(path)
}

/// The top-level items of the file, in source order.
fn exports(source: &[u8], root: Node<'_>) -> Vec<ExportEdge> {
    let mut cursor = root.walk();
    root.named_children(&mut cursor)
        .filter(|node| EXPORTED_ITEMS.contains(&node.kind()))
        .filter_map(|item| {
            let name = item.child_by_field_name("name")?;
            Some(ExportEdge {
                name: text(name, source)?.to_string(),
                name_start: name.start_byte() as u32,
            })
        })
        .collect()
}

/// One edge per name a `use` binds, and one module-only edge per glob, in source order.
fn imports(source: &[u8], root: Node<'_>) -> Vec<ImportEdge> {
    let mut out = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == "use_declaration" {
            if let Some(argument) = node.child_by_field_name("argument") {
                use_clause(source, argument, &mut out);
            }
            continue;
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    out.sort_by_key(|edge| edge.local_start);
    out
}

/// The imports of a `use` clause: a path, an alias, a list or a glob, with the nested lists
/// flattened onto the path before them.
fn use_clause(source: &[u8], clause: Node<'_>, out: &mut Vec<ImportEdge>) {
    let mut pending = vec![(clause, String::new())];
    while let Some((node, prefix)) = pending.pop() {
        match node.kind() {
            "use_list" => {
                let mut cursor = node.walk();
                pending.extend(node.named_children(&mut cursor).map(|child| (child, prefix.clone())));
            }
            "scoped_use_list" => {
                let path = node
                    .child_by_field_name("path")
                    .and_then(|path| path_text(path, source))
                    .unwrap_or_default();
                if let Some(list) = node.child_by_field_name("list") {
                    pending.push((list, join(&prefix, &path)));
                }
            }
            "use_wildcard" => out.push(glob(source, node, &prefix)),
            "use_as_clause" => out.extend(alias(source, node, &prefix)),
            "self" => out.extend(self_import(node, &prefix)),
            "identifier" | "scoped_identifier" => out.extend(name(source, node, &prefix)),
            _ => {}
        }
    }
}

fn edge(local: &str, specifier: String, imported: Option<&str>, local_start: usize) -> ImportEdge {
    ImportEdge {
        local: local.to_string(),
        specifier,
        imported: imported.map(str::to_string),
        is_type: false,
        local_start: local_start as u32,
        module_only: local.is_empty(),
    }
}

/// `use a::b::C;`, `use c;` and a name in a list: binds the last segment.
fn name(source: &[u8], node: Node<'_>, prefix: &str) -> Option<ImportEdge> {
    let bound = if node.kind() == "scoped_identifier" {
        node.child_by_field_name("name")?
    } else {
        node
    };
    if bound.kind() != "identifier" {
        return None;
    }
    let local = text(bound, source)?;
    let specifier = join(prefix, &path_text(node, source)?);
    let imported = (specifier != local).then_some(local);
    Some(edge(local, specifier, imported, bound.start_byte()))
}

/// `use a::b as c;`: binds the alias. An alias of `_` binds nothing.
fn alias(source: &[u8], node: Node<'_>, prefix: &str) -> Option<ImportEdge> {
    let path = node.child_by_field_name("path")?;
    let alias = node.child_by_field_name("alias")?;
    let is_module = path.kind() == "self";
    let specifier = if is_module {
        prefix.to_string()
    } else {
        join(prefix, &path_text(path, source)?)
    };
    let imported = (!is_module).then(|| last_segment(&specifier).to_string());
    let local = match text(alias, source)? {
        "_" => "",
        local => local,
    };
    let start = if local.is_empty() {
        path.start_byte()
    } else {
        alias.start_byte()
    };
    Some(edge(local, specifier, imported.as_deref(), start))
}

/// `use a::b::{self};`: binds `b`, the module itself.
fn self_import(node: Node<'_>, prefix: &str) -> Option<ImportEdge> {
    if prefix.is_empty() {
        return None;
    }
    Some(edge(last_segment(prefix), prefix.to_string(), None, node.start_byte()))
}

/// `use a::b::*;`: a module-only import of `a::b`, anchored on the glob.
fn glob(source: &[u8], node: Node<'_>, prefix: &str) -> ImportEdge {
    let mut cursor = node.walk();
    let path = node
        .named_children(&mut cursor)
        .next()
        .and_then(|path| path_text(path, source))
        .unwrap_or_default();
    edge("", join(prefix, &path), None, node.start_byte())
}
