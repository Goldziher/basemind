use std::path::Path;

use super::*;
use crate::intel::model::ImportEdge;
use crate::intel::resolve::resolve_file;

fn offset(source: &str, needle: &str) -> u32 {
    u32::try_from(
        source
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} is not in the source")),
    )
    .unwrap()
}

fn specifiers(imports: &[ImportEdge]) -> Vec<&str> {
    imports.iter().map(|import| import.specifier.as_str()).collect()
}

#[test]
fn a_declaration_is_an_export_keyed_by_its_fully_qualified_name() {
    let source =
        "<?php\nnamespace App\\Models;\nclass User {}\ninterface Named {}\nfunction make() {}\nconst LIMIT = 3;\n";
    let refs = resolve(source.as_bytes()).unwrap();
    let exports: Vec<(&str, u32)> = refs.exports.iter().map(|e| (e.name.as_str(), e.name_start)).collect();
    assert_eq!(
        exports,
        [
            ("App\\Models\\User", offset(source, "User")),
            ("App\\Models\\Named", offset(source, "Named")),
            ("App\\Models\\make", offset(source, "make")),
            ("App\\Models\\LIMIT", offset(source, "LIMIT")),
        ]
    );
    assert_eq!(refs.engine, Some(ResolveEngine::Mago));
}

#[test]
fn a_use_of_a_name_declared_in_the_same_file_is_an_intra_edge() {
    let source = "<?php\nnamespace App;\nclass Box {}\nfunction make() { return new Box(); }\n";
    let refs = resolve(source.as_bytes()).unwrap();
    let def = offset(source, "Box");
    let use_start = offset(source, "new Box") + 4;
    assert_eq!(
        refs.intra,
        [ResolvedEdge {
            use_start,
            use_end: use_start + 3,
            def_start: def,
            def_end: def + 3,
        }]
    );
    assert!(refs.imports.is_empty(), "{:?}", refs.imports);
}

#[test]
fn two_classes_of_one_name_in_different_namespaces_import_different_names() {
    let source = "<?php\nnamespace App;\nuse Lib\\A\\Item;\nuse Lib\\B\\Item as Other;\nnew Item(); new Other();\n";
    let refs = resolve(source.as_bytes()).unwrap();
    let uses: Vec<(&str, u32)> = refs
        .imports
        .iter()
        .map(|i| (i.specifier.as_str(), i.local_start))
        .collect();
    assert_eq!(
        uses,
        [
            ("Lib\\A\\Item", offset(source, "new Item") + 4),
            ("Lib\\B\\Item", offset(source, "new Other") + 4),
        ]
    );
}

#[test]
fn use_statements_and_group_prefixes_are_not_uses() {
    let source =
        "<?php\nnamespace App;\nuse Lib\\Util\\{Str, Arr};\nuse Lib\\Models\\User;\nStr::snake(); new User();\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(specifiers(&refs.imports), ["Lib\\Util\\Str", "Lib\\Models\\User"]);
    assert_eq!(refs.imports[0].local_start, offset(source, "Str::snake"));
}

#[test]
fn an_unqualified_function_also_imports_its_global_fallback() {
    let source = "<?php\nnamespace App;\nhelper();\n\\helper();\nOther\\helper();\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(
        specifiers(&refs.imports),
        ["App\\helper", "helper", "helper", "App\\Other\\helper"]
    );
    let namespaced = &refs.imports[0];
    let global = &refs.imports[1];
    assert_eq!(
        (namespaced.local_start, global.local_start),
        (offset(source, "helper();"), offset(source, "helper();"))
    );
}

#[test]
fn an_imported_name_has_no_global_fallback() {
    let source = "<?php\nnamespace App;\nuse Lib\\Item;\nnew Item();\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(specifiers(&refs.imports), ["Lib\\Item"]);
}

#[test]
fn a_file_mago_rejects_degrades_to_the_tree_sitter_facts() {
    let source = b"<?php\nclass {\n";
    assert_eq!(resolve(source).unwrap_err(), DegradedReason::Error);
    let refs = resolve_file("php", Path::new("bad.php"), source, true);
    assert_eq!(refs.degraded_reason, Some(DegradedReason::Error));
    assert_ne!(refs.engine, Some(ResolveEngine::Mago));
}

#[test]
fn a_non_utf8_file_is_reported_as_such() {
    assert_eq!(resolve(b"<?php\n\xff\xfe\n").unwrap_err(), DegradedReason::NonUtf8);
}

#[test]
fn resolve_file_uses_mago_only_when_precise_resolution_is_on() {
    let source = b"<?php\nnamespace App;\nclass A {}\nnew A();\n";
    let precise = resolve_file("php", Path::new("a.php"), source, true);
    assert_eq!(
        (precise.engine, precise.degraded_reason),
        (Some(ResolveEngine::Mago), None)
    );
    let coarse = resolve_file("php", Path::new("a.php"), source, false);
    assert_ne!(coarse.engine, Some(ResolveEngine::Mago));
    assert!(coarse.exports.is_empty());
}

#[test]
fn the_cache_stamp_follows_the_engine_choice() {
    assert_ne!(stamp_for(true), 0);
    assert_eq!(stamp_for(false), 0);
}
