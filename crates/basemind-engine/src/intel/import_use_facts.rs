//! The import, export and use facts of the languages whose `locals` query defines no import
//! binding: Swift and Scala, and the module-wide imports of C#, Kotlin and Rust (see
//! [`crate::intel::import_use_wildcards`]).
//!
//! The import join ([`crate::intel::module_import_join`]) redirects each edge from a use to an import
//! binding to the imported definition. A language whose `locals` query binds no import has no such
//! edge, so this module records the imports a file names, the top-level declarations other files can
//! import, and one edge from every unbound use of an imported name to its binding. The use edges are
//! by name: an identifier spelled like the imported name that no in-file definition already binds, and
//! that is no member access, no declaration name and no part of an import.
//!
//! An import of a whole module (a Swift `import Foo`, a C# `using Ns;`, a Scala `import a.b._`, a Kotlin
//! `import a.b.*`, a Rust `use a::b::*;`) binds
//! no name. It is recorded as a [`ImportEdge::module_only`] import, and the file's uses no definition
//! binds are recorded as [`UnboundRef`]s, so the module-wide join
//! ([`crate::intel::module_import_join::bind_module_wide`]) can bind a name to its one declaration in
//! the module's files.

use ahash::{AHashMap, AHashSet};

use crate::intel::import_use_wildcards::{kotlin_member_or_declaration, rust_member_or_declaration};
use crate::intel::model::{DegradedReason, ExportEdge, FileResolvedRefs, ImportEdge, ResolvedEdge, UnboundRef};
use crate::intel::module_namespaces::{scala_specifiers, using_namespace};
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
        "csharp" => &["identifier"],
        "kotlin" => &["simple_identifier", "type_identifier"],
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
    record_unbound_uses("swift", source, root, out);
}

/// Record the `using Ns;` namespace imports of a C# file and the uses no definition binds. The file's
/// in-file edges (`out.intra`) must already be filled.
pub(crate) fn populate_csharp(source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "using_directive" {
            let specifier = node.utf8_text(source).ok().and_then(using_namespace);
            push_module_only(specifier, node, out);
            continue;
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    out.imports.sort_by_key(|import| import.local_start);
    record_unbound_uses("csharp", source, root, out);
}

/// Record the wildcard imports of a Scala file (`import a.b._`, `import a.{C, _}`) as module-only
/// imports and the uses no definition binds.
fn populate_scala_modules(source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_declaration" {
            let raw = node.utf8_text(source).unwrap_or_default();
            for (parts, names_declaration) in scala_specifiers(raw) {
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
    record_unbound_uses("scala", source, root, out);
}

/// Record `specifier` as an import of a whole module, anchored at `node`.
pub(crate) fn push_module_only(specifier: Option<String>, node: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    let Some(specifier) = specifier else { return };
    out.imports.push(ImportEdge {
        local: String::new(),
        specifier,
        imported: None,
        is_type: false,
        local_start: node.start_byte() as u32,
        module_only: true,
    });
}

/// Most unbound uses a file records for the module-wide join before it is marked
/// [`DegradedReason::NodeCap`].
const MAX_UNBOUND_PER_FILE: usize = 16_384;

/// Record the identifiers no definition of the file and no item import binds, for the join of a
/// module-wide import (which binds no name of its own) to bind to a declaration of the module.
/// Nothing is recorded for a file without such an import.
pub(crate) fn record_unbound_uses(
    lang: LangId,
    source: &[u8],
    root: tree_sitter::Node<'_>,
    out: &mut FileResolvedRefs,
) {
    if !out
        .imports
        .iter()
        .any(|import| import.module_only && import.imported.is_none())
    {
        return;
    }
    let bound: AHashSet<u32> = out.intra.iter().map(|edge| edge.use_start).collect();
    let kinds = use_kinds(lang);
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if is_outside_uses(node) {
            continue;
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
        if !kinds.contains(&node.kind())
            || is_member_or_declaration(lang, node)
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

/// Bind the uses of the names the imports of a Scala file already recorded, and record its wildcard
/// imports with the uses no definition binds.
pub(crate) fn populate_uses(lang: LangId, source: &[u8], out: &mut FileResolvedRefs) {
    let Ok(ParseOutcome::Ok(tree)) = with_parser(lang, |p| parse_with_default_timeout(p, source)) else {
        return;
    };
    let root = tree.root_node();
    bind_uses(lang, source, root, out);
    populate_scala_modules(source, root, out);
}

/// Whether the walk for uses skips `node` and its subtree: an import (its names are no uses), a
/// package name, or the name of a namespace declaration.
fn is_outside_uses(node: tree_sitter::Node<'_>) -> bool {
    if matches!(
        node.kind(),
        "import_declaration"
            | "using_directive"
            | "package_identifier"
            | "use_declaration"
            | "extern_crate_declaration"
            | "attribute_item"
            | "inner_attribute_item"
            | "package_header"
            | "import_header"
    ) {
        return true;
    }
    node.parent().is_some_and(|parent| {
        matches!(
            parent.kind(),
            "namespace_declaration" | "file_scoped_namespace_declaration"
        ) && parent.child_by_field_name("name") == Some(node)
    })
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
        if is_outside_uses(node) {
            continue;
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
        if !kinds.contains(&node.kind()) || is_member_or_declaration(lang, node) {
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
fn is_member_or_declaration(lang: LangId, node: tree_sitter::Node<'_>) -> bool {
    match lang {
        "rust" => rust_member_or_declaration(node),
        "kotlin" => kotlin_member_or_declaration(node),
        _ => generic_member_or_declaration(node),
    }
}

fn generic_member_or_declaration(node: tree_sitter::Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        "navigation_suffix" => true,
        "field_expression" => parent.child_by_field_name("field") == Some(node),
        "pattern" => parent
            .parent()
            .is_some_and(|owner| owner.child_by_field_name("name") == Some(parent)),
        "val_definition" | "var_definition" => parent.child_by_field_name("pattern") == Some(node),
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

    fn csharp(source: &str) -> FileResolvedRefs {
        let _ = crate::lang::ensure_grammars();
        let mut facts = FileResolvedRefs::new("csharp");
        let tree = with_parser("csharp", |p| parse_with_default_timeout(p, source.as_bytes()));
        let Ok(ParseOutcome::Ok(tree)) = tree else {
            panic!("the fixture parses");
        };
        populate_csharp(source.as_bytes(), tree.root_node(), &mut facts);
        facts
    }

    fn scala(source: &str) -> FileResolvedRefs {
        let _ = crate::lang::ensure_grammars();
        let mut facts = FileResolvedRefs::new("scala");
        populate_uses("scala", source.as_bytes(), &mut facts);
        facts
    }

    fn modules(facts: &FileResolvedRefs) -> Vec<&str> {
        let mut specifiers: Vec<&str> = facts
            .imports
            .iter()
            .filter(|import| import.module_only)
            .map(|import| import.specifier.as_str())
            .collect();
        specifiers.sort_unstable();
        specifiers
    }

    fn unbound_names(facts: &FileResolvedRefs) -> Vec<&str> {
        facts.unbound.iter().map(|r| r.path[0].as_str()).collect()
    }

    #[test]
    fn a_csharp_namespace_using_is_a_module_import_and_an_alias_or_static_using_is_not() {
        let source = "using Acme.Shapes;\nusing static Acme.Util.Math;\nusing R = Acme.Other.Round;\nnamespace App;\n\npublic class User {\n    Circle field = new Circle();\n}\n";
        let facts = csharp(source);
        assert_eq!(modules(&facts), ["Acme.Shapes"]);
        let module = facts.imports.iter().find(|import| import.module_only).expect("module");
        assert_eq!(module.local_start, start(source, "using Acme.Shapes", "using"));
        let circles: Vec<u32> = facts
            .unbound
            .iter()
            .filter(|r| r.path[0] == "Circle")
            .map(|r| r.start)
            .collect();
        assert_eq!(
            circles,
            [
                start(source, "    Circle field", "Circle"),
                start(source, "new Circle", "Circle")
            ]
        );
        assert!(
            !unbound_names(&facts)
                .iter()
                .any(|name| matches!(*name, "Acme" | "App" | "Shapes")),
            "no part of a using or a namespace name is a use"
        );
    }

    #[test]
    fn a_csharp_member_access_and_a_declaration_name_are_no_uses() {
        let facts = csharp("using Acme;\nclass A {\n    void Run() { Helper.Go(); }\n}\n");
        let names = unbound_names(&facts);
        assert!(names.contains(&"Helper"), "{names:?}");
        assert!(
            !names.contains(&"Go") && !names.contains(&"Run") && !names.contains(&"A"),
            "{names:?}"
        );
    }

    #[test]
    fn a_csharp_file_without_a_namespace_using_records_no_unbound_use() {
        assert!(
            csharp("using R = Acme.Round;\nclass A { Circle c; }\n")
                .unbound
                .is_empty()
        );
    }

    #[test]
    fn a_scala_wildcard_import_is_a_module_import_and_a_named_import_is_not() {
        let source = "package app\n\nimport acme.shapes._\nimport acme.util.Helper\nimport acme.more.{Extra, _}\n\nobject App {\n  val c = new Circle()\n}\n";
        let facts = scala(source);
        assert_eq!(modules(&facts), ["acme.more", "acme.shapes"]);
        assert_eq!(unbound_names(&facts), ["Circle"]);
        assert_eq!(facts.unbound[0].start, start(source, "new Circle", "Circle"));
    }

    #[test]
    fn a_scala_file_without_a_wildcard_import_records_no_unbound_use() {
        assert!(
            scala("package app\n\nimport acme.util.Helper\nobject App { val c = new Circle() }\n")
                .unbound
                .is_empty()
        );
    }
}
