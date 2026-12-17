//! The import, export and use facts of the languages whose `locals` query defines no import
//! binding: Swift and Scala.
//!
//! The import join ([`crate::intel::module_import_join`]) redirects each edge from a use to an import
//! binding to the imported definition. A language whose `locals` query binds no import has no such
//! edge, so this module records the imports a file names, the top-level declarations other files can
//! import, and one edge from every unbound use of an imported name to its binding. The use edges are
//! by name: an identifier spelled like the imported name that no in-file definition already binds, and
//! that is no member access, no declaration name and no part of an import.

use ahash::{AHashMap, AHashSet};

use crate::intel::model::{DegradedReason, ExportEdge, FileResolvedRefs, ImportEdge, ResolvedEdge, UnboundRef};
use crate::intel::module_swift::item_import;
use crate::lang::{LangId, ParseOutcome, parse_with_default_timeout, with_parser};

/// The node kinds of a Swift top-level declaration that other files can import, by the field that
/// holds the name.
const SWIFT_DECLARATIONS: [&str; 4] = [
    "class_declaration",
    "protocol_declaration",
    "function_declaration",
    "typealias_declaration",
];

/// The node kinds that spell a use of a name, per language.
fn use_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        "swift" => &["simple_identifier", "type_identifier"],
        _ => &["identifier", "type_identifier"],
    }
}

/// Fill the imports, exports and import-bound uses of a Swift file.
pub(crate) fn populate_swift(source: &[u8], out: &mut FileResolvedRefs) {
    let Ok(ParseOutcome::Ok(tree)) = with_parser("swift", |p| parse_with_default_timeout(p, source)) else {
        return;
    };
    let root = tree.root_node();
    swift_imports(source, root, out);
    swift_exports(source, root, out);
    bind_uses("swift", source, root, out);
    record_unbound_uses(source, root, out);
}

/// Most unbound uses a Swift file records for the module-wide join before it is marked
/// [`DegradedReason::NodeCap`].
const MAX_UNBOUND_PER_FILE: usize = 16_384;

/// Record the identifiers no definition of the file and no item import binds, for the join of a
/// module-wide `import Foo` (which binds no name of its own) to bind to a declaration of the module.
/// Nothing is recorded for a file without such an import.
fn record_unbound_uses(source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    if !out.imports.iter().any(|import| import.module_only) {
        return;
    }
    let bound: AHashSet<u32> = out.intra.iter().map(|edge| edge.use_start).collect();
    let kinds = use_kinds("swift");
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_declaration" {
            continue;
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
        if !kinds.contains(&node.kind())
            || is_member_or_declaration(node)
            || bound.contains(&(node.start_byte() as u32))
        {
            continue;
        }
        let Ok(text) = node.utf8_text(source) else { continue };
        if out.unbound.len() >= MAX_UNBOUND_PER_FILE {
            out.degraded_reason = Some(DegradedReason::NodeCap);
            break;
        }
        out.unbound.push(UnboundRef {
            path: vec![text.to_string()],
            start: node.start_byte() as u32,
            end: node.end_byte() as u32,
        });
    }
    out.unbound.sort_by(|a, b| (a.start, &a.path).cmp(&(b.start, &b.path)));
}

/// Bind the uses of the names the imports of a file already recorded (Scala).
pub(crate) fn populate_uses(lang: LangId, source: &[u8], out: &mut FileResolvedRefs) {
    let Ok(ParseOutcome::Ok(tree)) = with_parser(lang, |p| parse_with_default_timeout(p, source)) else {
        return;
    };
    bind_uses(lang, source, tree.root_node(), out);
}

/// One import per `import <kind> Module.Item` declaration, bound at the item's own identifier.
fn swift_imports(source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    let mut cursor = root.walk();
    for declaration in root
        .children(&mut cursor)
        .filter(|node| node.kind() == "import_declaration")
    {
        let Ok(raw) = declaration.utf8_text(source) else {
            continue;
        };
        let Some(item) = item_import(raw) else {
            push_module_import(declaration, source, out);
            continue;
        };
        let Some(last) = last_identifier(declaration) else {
            continue;
        };
        out.imports.push(ImportEdge {
            local: item.item.to_string(),
            specifier: item.module.to_string(),
            imported: Some(item.item.to_string()),
            is_type: false,
            local_start: last.start_byte() as u32,
            module_only: false,
        });
    }
}

/// Record `import Foo` as a module-only import: it binds no name, and the join of the uses no file
/// binds reads the module it names.
fn push_module_import(declaration: tree_sitter::Node<'_>, source: &[u8], out: &mut FileResolvedRefs) {
    let mut cursor = declaration.walk();
    let Some(path) = declaration
        .children(&mut cursor)
        .find(|node| node.kind() == "identifier")
    else {
        return;
    };
    let Ok(module) = path.utf8_text(source) else { return };
    out.imports.push(ImportEdge {
        local: String::new(),
        specifier: module.to_string(),
        imported: None,
        is_type: false,
        local_start: path.start_byte() as u32,
        module_only: true,
    });
}

/// The last `simple_identifier` of the path of an import declaration.
fn last_identifier(declaration: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut cursor = declaration.walk();
    let path = declaration
        .children(&mut cursor)
        .find(|node| node.kind() == "identifier")?;
    let mut inner = path.walk();
    path.children(&mut inner)
        .filter(|node| node.kind() == "simple_identifier")
        .last()
}

/// The classes, structs, enums, actors, protocols, functions and type aliases a Swift file declares
/// at the top level without `private` or `fileprivate`. An extension declares no name.
fn swift_exports(source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    let mut cursor = root.walk();
    for declaration in root
        .children(&mut cursor)
        .filter(|node| SWIFT_DECLARATIONS.contains(&node.kind()))
    {
        let is_extension = declaration
            .child_by_field_name("declaration_kind")
            .and_then(|kind| kind.utf8_text(source).ok())
            == Some("extension");
        if is_extension || is_file_private(declaration, source) {
            continue;
        }
        let Some(name) = declaration.child_by_field_name("name") else {
            continue;
        };
        let Ok(text) = name.utf8_text(source) else { continue };
        out.exports.push(ExportEdge {
            name: text.to_string(),
            name_start: name.start_byte() as u32,
        });
    }
}

/// Whether the modifiers of `declaration` restrict it to its own file.
fn is_file_private(declaration: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    let mut cursor = declaration.walk();
    declaration
        .children(&mut cursor)
        .filter(|node| node.kind() == "modifiers")
        .filter_map(|modifiers| modifiers.utf8_text(source).ok())
        .any(|text| {
            text.split_whitespace()
                .any(|word| matches!(word, "private" | "fileprivate"))
        })
}

/// Add an edge from every unbound use of an imported name to the import binding. A use a `locals`
/// edge already binds keeps that edge.
fn bind_uses(lang: LangId, source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    let bindings: AHashMap<&str, u32> = out
        .imports
        .iter()
        .filter(|import| !import.module_only && import.imported.is_some())
        .map(|import| (import.local.as_str(), import.local_start))
        .collect();
    if bindings.is_empty() {
        return;
    }
    let bound: AHashSet<u32> = out.intra.iter().map(|edge| edge.use_start).collect();
    let kinds = use_kinds(lang);
    let mut edges = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_declaration" {
            continue;
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
        if !kinds.contains(&node.kind()) || is_member_or_declaration(node) {
            continue;
        }
        let Ok(text) = node.utf8_text(source) else { continue };
        let Some(&def_start) = bindings.get(text) else {
            continue;
        };
        let use_start = node.start_byte() as u32;
        if bound.contains(&use_start) {
            continue;
        }
        edges.push(ResolvedEdge {
            use_start,
            use_end: node.end_byte() as u32,
            def_start,
            def_end: def_start + text.len() as u32,
        });
    }
    edges.sort_by_key(|edge| edge.use_start);
    out.intra.extend(edges);
    out.intra.sort_by_key(|edge| edge.use_start);
}

/// Whether `node` is the member of an access (`a.Name`) or the name a declaration introduces, neither
/// of which uses the imported name.
fn is_member_or_declaration(node: tree_sitter::Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        "navigation_suffix" => true,
        "field_expression" => parent.child_by_field_name("field") == Some(node),
        "pattern" => parent
            .parent()
            .is_some_and(|owner| owner.child_by_field_name("name") == Some(parent)),
        _ => parent.child_by_field_name("name") == Some(node),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swift(source: &str) -> FileResolvedRefs {
        let _ = crate::lang::ensure_grammars();
        let mut facts = FileResolvedRefs::new("swift");
        populate_swift(source.as_bytes(), &mut facts);
        facts
    }

    fn start(source: &str, anchor: &str, needle: &str) -> u32 {
        let at = source.find(anchor).expect("anchor");
        (at + source[at..].find(needle).expect("needle")) as u32
    }

    const SOURCE: &str = "import Foundation\nimport struct Core.Widget\n\nfinal class App {\n    let w = Widget()\n}\n\nprivate func hidden() {}\npublic func shown() {}\nextension App {}\n";

    #[test]
    fn an_item_import_is_recorded_at_the_item_name() {
        let facts = swift(SOURCE);
        let items: Vec<_> = facts.imports.iter().filter(|import| !import.module_only).collect();
        assert_eq!(items.len(), 1);
        let import = items[0];
        assert_eq!(import.specifier, "Core");
        assert_eq!(import.imported.as_deref(), Some("Widget"));
        assert_eq!(import.local_start, start(SOURCE, "import struct", "Widget"));
    }

    #[test]
    fn a_module_import_is_a_module_only_import_and_its_unbound_uses_are_recorded() {
        let source =
            "import Foundation\nimport struct Core.Widget\n\nfinal class App {\n    let g = Gadget(Widget())\n}\n";
        let facts = swift(source);
        let module: Vec<_> = facts.imports.iter().filter(|import| import.module_only).collect();
        assert_eq!(module.len(), 1);
        assert_eq!(module[0].specifier, "Foundation");
        assert_eq!(module[0].local_start, start(source, "import Foundation", "Foundation"));
        let names: Vec<(&str, u32)> = facts.unbound.iter().map(|r| (r.path[0].as_str(), r.start)).collect();
        assert_eq!(names, [("Gadget", start(source, "let g", "Gadget"))]);
    }

    #[test]
    fn a_file_without_a_module_import_records_no_unbound_use() {
        let facts = swift("import struct Core.Widget\nlet w = Widget()\nlet x = Other()\n");
        assert!(facts.unbound.is_empty());
    }

    #[test]
    fn a_use_of_the_imported_name_binds_to_the_import() {
        let facts = swift(SOURCE);
        let use_start = start(SOURCE, "let w", "Widget");
        let edge = facts
            .intra
            .iter()
            .find(|edge| edge.use_start == use_start)
            .expect("the use");
        assert_eq!(edge.def_start, start(SOURCE, "import struct", "Widget"));
        assert_eq!(facts.intra.len(), 1, "the import itself is no use");
    }

    #[test]
    fn exports_are_the_non_private_top_level_declarations() {
        let facts = swift(SOURCE);
        let names: Vec<&str> = facts.exports.iter().map(|export| export.name.as_str()).collect();
        assert_eq!(names, ["App", "shown"]);
    }
}
