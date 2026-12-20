//! The wildcard imports of Kotlin and Rust as module-only imports, and the uses no definition binds.

use crate::intel::model::FileResolvedRefs;
use crate::intel::stackgraph::resolve_stackgraph_detailed;

fn facts(lang: &'static str, source: &str) -> FileResolvedRefs {
    let _ = crate::lang::ensure_grammars();
    resolve_stackgraph_detailed(lang, source.as_bytes()).expect("the fixture resolves")
}

fn modules(refs: &FileResolvedRefs) -> Vec<&str> {
    let mut specifiers: Vec<&str> = refs
        .imports
        .iter()
        .filter(|import| import.module_only)
        .map(|import| import.specifier.as_str())
        .collect();
    specifiers.sort_unstable();
    specifiers
}

fn unbound_names(refs: &FileResolvedRefs) -> Vec<&str> {
    refs.unbound.iter().map(|r| r.path[0].as_str()).collect()
}

fn start(source: &str, anchor: &str, needle: &str) -> u32 {
    let at = source.find(anchor).expect("anchor");
    (at + source[at..].find(needle).expect("needle")) as u32
}

const KOTLIN: &str = "package app\n\nimport acme.shapes.*\nimport acme.util.Helper\nimport acme.other.Thing as Alias\n\nfun run() {\n    val c = Circle()\n    val q = acme.shapes.Square()\n    val Local = 1\n}\n";

#[test]
fn a_kotlin_wildcard_import_is_a_module_import_of_its_package_and_an_item_or_alias_import_is_not() {
    let refs = facts("kotlin", KOTLIN);
    assert_eq!(modules(&refs), ["acme.shapes"]);
    let module = refs.imports.iter().find(|import| import.module_only).expect("module");
    assert_eq!(module.local_start, start(KOTLIN, "import acme.shapes", "import"));
}

#[test]
fn a_kotlin_use_no_definition_binds_is_recorded_and_a_qualified_name_or_declaration_is_not() {
    let refs = facts("kotlin", KOTLIN);
    let names = unbound_names(&refs);
    let circle: Vec<u32> = refs
        .unbound
        .iter()
        .filter(|r| r.path[0] == "Circle")
        .map(|r| r.start)
        .collect();
    assert_eq!(circle, [start(KOTLIN, "val c", "Circle")]);
    assert!(
        !names.iter().any(|name| matches!(
            *name,
            "Square" | "shapes" | "Local" | "Helper" | "Thing" | "Alias" | "run"
        )),
        "{names:?}"
    );
}

#[test]
fn a_kotlin_file_with_only_item_and_alias_imports_records_no_unbound_use() {
    let refs = facts(
        "kotlin",
        "package app\n\nimport acme.util.Helper\nimport acme.other.Thing as Alias\n\nfun run() {\n    val c = Circle()\n}\n",
    );
    assert!(modules(&refs).is_empty());
    assert!(refs.unbound.is_empty());
}

const RUST: &str = "use crate::shapes::*;\nuse crate::util as u;\nuse crate::other::Thing as Alias;\n\npub fn run() -> Circle {\n    let local = crate::other::Square::new();\n    Circle {}\n}\n";

#[test]
fn a_rust_glob_is_a_module_import_of_its_path_and_an_alias_is_not() {
    let refs = facts("rust", RUST);
    assert_eq!(modules(&refs), ["crate::shapes"]);
}

#[test]
fn a_rust_use_no_definition_binds_is_recorded_and_a_qualified_name_or_pattern_is_not() {
    let refs = facts("rust", RUST);
    let names = unbound_names(&refs);
    let circle: Vec<u32> = refs
        .unbound
        .iter()
        .filter(|r| r.path[0] == "Circle")
        .map(|r| r.start)
        .collect();
    assert_eq!(
        circle,
        [
            start(RUST, "-> Circle", "Circle"),
            start(RUST, "    Circle {}", "Circle")
        ]
    );
    assert!(
        !names.iter().any(|name| matches!(
            *name,
            "Square" | "new" | "local" | "run" | "Thing" | "Alias" | "u" | "shapes"
        )),
        "{names:?}"
    );
}

#[test]
fn a_rust_file_with_only_named_and_aliased_uses_records_no_unbound_use() {
    let refs = facts(
        "rust",
        "use crate::a as c;\nuse crate::b::D as E;\nuse crate::f::G;\nfn run() -> Missing {}\n",
    );
    assert!(modules(&refs).is_empty());
    assert!(refs.unbound.is_empty());
}
