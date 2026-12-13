//! The Kotlin, PHP, Ruby, Scala and Swift overrides (`src/queries/<lang>.scm`) replace the adapted
//! TSLP `tags.scm` fallback for every section. Each fixture exercises a class, an interface or base
//! and a call site, and the tests hold the outline, the calls (callee and position) and the
//! implementation rows of every language to the fixture.

use super::{Call, FileMapL1, SymbolKind};
use crate::lang::{QueryKind, extract_section, language, try_get_query, tslp_tags_adapted, with_parser};
use tree_sitter::{Query, Tree};

const KOTLIN: &str = include_str!("../../../../tests/fixtures/kotlin/Shapes.kt");
const PHP: &str = include_str!("../../../../tests/fixtures/php/Shapes.php");
const RUBY: &str = include_str!("../../../../tests/fixtures/ruby/shapes.rb");
const RUBY_META: &str = include_str!("../../../../tests/fixtures/ruby/metaprogramming.rb");
const SCALA: &str = include_str!("../../../../tests/fixtures/scala/Shapes.scala");
const SWIFT: &str = include_str!("../../../../tests/fixtures/swift/Shapes.swift");

fn outline(lang: &'static str, source: &str) -> FileMapL1 {
    super::l1::extract_l1(lang, source.as_bytes()).expect("the fixture outlines")
}

fn calls(lang: &'static str, source: &str) -> Vec<Call> {
    super::l2::extract_l2(lang, source.as_bytes())
        .expect("the fixture's calls extract")
        .calls
}

fn has(l1: &FileMapL1, name: &str, kind: SymbolKind) -> bool {
    l1.symbols.iter().any(|s| s.name == name && s.kind == kind)
}

/// The `(implementor, interface)` rows, sorted so a test names them as a set.
fn implementations(l1: &FileMapL1) -> Vec<(&str, &str)> {
    let mut pairs: Vec<(&str, &str)> = l1
        .implementations
        .iter()
        .map(|i| (i.impl_type.as_str(), i.trait_name.as_str()))
        .collect();
    pairs.sort();
    pairs
}

/// The call at `callee` on the 0-based `row`, panicking with the whole list when it is not there.
fn call_at<'a>(calls: &'a [Call], callee: &str, row: u32) -> &'a Call {
    calls
        .iter()
        .find(|c| c.callee == callee && c.start_row == row)
        .unwrap_or_else(|| panic!("no call to {callee} on row {row}: {calls:?}"))
}

/// The `symbol.name` captures a query yields on `source`, as `(start byte, end byte)` spans. The
/// override refines kinds the fallback guessed (a Kotlin `interface` is a `class_declaration`, a
/// PHP method a `function`), so parity is over the captured declaration names; the outline tests
/// below pin the kinds.
fn name_captures(query: &Query, tree: &Tree, source: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    super::query_walk::for_each_match(query, tree.root_node(), source.as_bytes(), |m| {
        for cap in m.captures() {
            if super::capture_name(query, cap.index) == "symbol.name" {
                out.push((cap.node.start_byte(), cap.node.end_byte()));
            }
        }
    })
    .expect("query walk");
    out.sort();
    out
}

/// The override's symbol section is a superset of what the adapted TSLP tags extracted: every
/// declaration name the fallback found is still named.
fn assert_symbols_keep_the_fallback(lang: &'static str, source: &str) {
    let adapted = tslp_tags_adapted(lang).unwrap_or_else(|| panic!("TSLP ships a {lang} tags.scm"));
    let grammar = language(lang).expect("the grammar loads");
    let tree = with_parser(lang, |p| p.parse(source, None))
        .expect("the parser loads")
        .expect("the fixture parses");
    let fallback_src = extract_section(&adapted, QueryKind::Symbols.name()).expect("fallback section");
    let fallback = Query::new(&grammar, &fallback_src).expect("the fallback compiles");
    let ours = try_get_query(lang, QueryKind::Symbols)
        .expect("the override compiles")
        .expect("the override has a symbols section");
    let (want, got) = (
        name_captures(&fallback, &tree, source),
        name_captures(&ours, &tree, source),
    );
    assert!(!want.is_empty(), "the fixture exercises the {lang} fallback");
    assert!(!got.is_empty(), "the override names {lang} declarations");
    let missing: Vec<_> = want.iter().filter(|span| !got.contains(span)).collect();
    assert!(
        missing.is_empty(),
        "{lang} symbols lost fallback declarations: {missing:?}"
    );
}

#[test]
fn kotlin_symbols_keep_what_the_tslp_fallback_extracted() {
    assert_symbols_keep_the_fallback("kotlin", KOTLIN);
}

#[test]
fn php_symbols_keep_what_the_tslp_fallback_extracted() {
    assert_symbols_keep_the_fallback("php", PHP);
}

#[test]
fn ruby_symbols_keep_what_the_tslp_fallback_extracted() {
    assert_symbols_keep_the_fallback("ruby", RUBY);
}

#[test]
fn scala_symbols_keep_what_the_tslp_fallback_extracted() {
    assert_symbols_keep_the_fallback("scala", SCALA);
}

#[test]
fn swift_symbols_keep_what_the_tslp_fallback_extracted() {
    assert_symbols_keep_the_fallback("swift", SWIFT);
}

#[test]
fn kotlin_outline_lists_its_declarations() {
    let l1 = outline("kotlin", KOTLIN);
    for (name, kind) in [
        ("Shape", SymbolKind::Interface),
        ("Base", SymbolKind::Class),
        ("Circle", SymbolKind::Class),
        ("Helper", SymbolKind::Class),
        ("Delegating", SymbolKind::Class),
        ("area", SymbolKind::Method),
        ("scaled", SymbolKind::Method),
        ("radius", SymbolKind::Field),
        ("main", SymbolKind::Function),
    ] {
        assert!(has(&l1, name, kind), "missing {name} as {kind:?}: {:?}", l1.symbols);
    }
}

#[test]
fn kotlin_calls_name_the_invoked_function_and_constructor() {
    let l1 = outline("kotlin", KOTLIN);
    let calls = calls("kotlin", KOTLIN);
    assert!(
        has(&l1, "Circle", SymbolKind::Class),
        "the call resolves to the class: {:?}",
        l1.symbols
    );
    assert_eq!(call_at(&calls, "Circle", 13).start_col, 41);
    call_at(&calls, "area", 26);
    call_at(&calls, "println", 26);
    assert!(
        calls.iter().any(|c| c.callee == "Base"),
        "the `: Base(0)` constructor: {calls:?}"
    );
}

#[test]
fn kotlin_delegation_specifiers_are_implementations() {
    let l1 = outline("kotlin", KOTLIN);
    assert_eq!(
        implementations(&l1),
        [("Circle", "Base"), ("Circle", "Shape"), ("Delegating", "Shape")]
    );
}

#[test]
fn kotlin_import_header_is_an_import() {
    let l1 = outline("kotlin", KOTLIN);
    let modules: Vec<_> = l1.imports.iter().map(|i| i.module.as_deref()).collect();
    assert_eq!(modules, [Some("kotlin.math.PI")]);
}

#[test]
fn php_outline_lists_its_declarations() {
    let l1 = outline("php", PHP);
    for (name, kind) in [
        ("Geometry", SymbolKind::Module),
        ("Shape", SymbolKind::Interface),
        ("Named", SymbolKind::Trait),
        ("Base", SymbolKind::Class),
        ("Circle", SymbolKind::Class),
        ("area", SymbolKind::Method),
        ("name", SymbolKind::Method),
        ("radius", SymbolKind::Field),
        ("make", SymbolKind::Function),
    ] {
        assert!(has(&l1, name, kind), "missing {name} as {kind:?}: {:?}", l1.symbols);
    }
}

#[test]
fn php_calls_name_the_invoked_function_and_created_class() {
    let l1 = outline("php", PHP);
    let calls = calls("php", PHP);
    assert!(
        has(&l1, "Circle", SymbolKind::Class),
        "the call resolves to the class: {:?}",
        l1.symbols
    );
    assert_eq!(call_at(&calls, "Circle", 44).start_col, 19);
    call_at(&calls, "area", 49);
    assert_eq!(calls.iter().filter(|c| c.callee == "area").count(), 2, "{calls:?}");
}

#[test]
fn php_base_and_interface_clauses_are_implementations() {
    let l1 = outline("php", PHP);
    assert_eq!(
        implementations(&l1),
        [("Circle", "Base"), ("Circle", "Named"), ("Circle", "Shape")]
    );
}

#[test]
fn php_namespace_use_clauses_are_imports() {
    let l1 = outline("php", PHP);
    let pairs: Vec<_> = l1
        .imports
        .iter()
        .map(|i| (i.module.as_deref(), i.raw.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            (Some("Geometry\\Shapes\\Shape"), "use Geometry\\Shapes\\Shape;"),
            (
                Some("Geometry\\Shapes\\Base"),
                "use Geometry\\Shapes\\Base as BaseAlias;"
            ),
            (Some("strlen"), "use function strlen;"),
        ]
    );
}

#[test]
fn ruby_outline_lists_its_declarations() {
    let l1 = outline("ruby", RUBY);
    for (name, kind) in [
        ("Geometry", SymbolKind::Module),
        ("Shape", SymbolKind::Class),
        ("Circle", SymbolKind::Class),
        ("Arc", SymbolKind::Class),
        ("area", SymbolKind::Method),
        ("scaled", SymbolKind::Method),
        ("make", SymbolKind::Method),
    ] {
        assert!(has(&l1, name, kind), "missing {name} as {kind:?}: {:?}", l1.symbols);
    }
}

#[test]
fn ruby_calls_name_the_invoked_method() {
    let l1 = outline("ruby", RUBY);
    let calls = calls("ruby", RUBY);
    assert!(
        has(&l1, "area", SymbolKind::Method),
        "the call resolves to the method: {:?}",
        l1.symbols
    );
    assert_eq!(call_at(&calls, "area", 26).start_col, 12);
    call_at(&calls, "raise", 6);
    // A constructor call on a constant reports the class, not `new`.
    assert_eq!(calls.iter().filter(|c| c.callee == "new").count(), 0, "{calls:?}");
    assert_eq!(calls.iter().filter(|c| c.callee == "Circle").count(), 2, "{calls:?}");
}

#[test]
fn ruby_constant_references_and_bare_calls_are_call_sites() {
    let calls = calls("ruby", RUBY_META);
    // `Ledger.new` and `Billing::Ledger.new` name the class; `prepare` and `compute` are bare calls.
    assert_eq!(call_at(&calls, "Ledger", 19).start_col, 15);
    assert_eq!(call_at(&calls, "Ledger", 20).start_col, 23);
    call_at(&calls, "prepare", 18);
    call_at(&calls, "compute", 21);
    assert!(calls.iter().all(|c| c.callee != "new"), "{calls:?}");
    call_at(&calls, "Struct", 2);
    call_at(&calls, "Data", 3);
}

#[test]
fn ruby_qualified_mixins_are_implementations() {
    let l1 = outline("ruby", RUBY_META);
    assert_eq!(
        implementations(&l1),
        [("Invoice", "Auditable"), ("Invoice", "Comparable")]
    );
}

#[test]
fn ruby_metaprogramming_declares_symbols() {
    let l1 = outline("ruby", RUBY_META);
    for (name, kind) in [
        ("Point", SymbolKind::Class),
        ("Pair", SymbolKind::Class),
        ("x", SymbolKind::Field),
        ("y", SymbolKind::Field),
        ("left", SymbolKind::Field),
        ("right", SymbolKind::Field),
        ("total", SymbolKind::Getter),
        ("currency", SymbolKind::Getter),
        ("note", SymbolKind::Setter),
        ("status", SymbolKind::Field),
        ("paid?", SymbolKind::Method),
        ("overdue?", SymbolKind::Method),
    ] {
        assert!(has(&l1, name, kind), "missing {name} as {kind:?}: {:?}", l1.symbols);
    }
    assert!(
        l1.symbols.iter().all(|s| !s.name.starts_with(':')),
        "a symbol literal keeps its colon: {:?}",
        l1.symbols
    );
}

#[test]
fn ruby_superclass_and_mixins_are_implementations() {
    let l1 = outline("ruby", RUBY);
    assert_eq!(
        implementations(&l1),
        [("Arc", "Shape"), ("Circle", "Comparable"), ("Circle", "Shape")]
    );
}

#[test]
fn ruby_require_calls_are_imports() {
    let l1 = outline("ruby", RUBY);
    let pairs: Vec<_> = l1
        .imports
        .iter()
        .map(|i| (i.module.as_deref(), i.raw.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            (Some("json"), "require 'json'"),
            (Some("shapes"), "require_relative 'shapes'"),
        ]
    );
}

#[test]
fn scala_outline_lists_its_declarations() {
    let l1 = outline("scala", SCALA);
    for (name, kind) in [
        ("geometry", SymbolKind::Module),
        ("Shape", SymbolKind::Interface),
        ("Base", SymbolKind::Class),
        ("Circle", SymbolKind::Class),
        ("Helper", SymbolKind::Class),
        ("Arc", SymbolKind::Class),
        ("area", SymbolKind::Function),
        ("scaled", SymbolKind::Function),
        ("radius", SymbolKind::Field),
    ] {
        assert!(has(&l1, name, kind), "missing {name} as {kind:?}: {:?}", l1.symbols);
    }
}

#[test]
fn scala_calls_name_the_invoked_function_and_constructed_type() {
    let l1 = outline("scala", SCALA);
    let calls = calls("scala", SCALA);
    assert!(
        has(&l1, "Circle", SymbolKind::Class),
        "the call resolves to the class: {:?}",
        l1.symbols
    );
    assert_eq!(call_at(&calls, "Circle", 15).start_col, 38);
    call_at(&calls, "toString", 25);
    // `new Circle(..)` in `scaled` and `make`, and `Circle(..)` (the companion apply) in `apply`. ~keep
    assert_eq!(calls.iter().filter(|c| c.callee == "Circle").count(), 3, "{calls:?}");
}

#[test]
fn scala_extends_clause_is_an_implementation() {
    let l1 = outline("scala", SCALA);
    assert_eq!(
        implementations(&l1),
        [
            ("Arc", "Base"),
            ("Arc", "Shape"),
            ("Circle", "Base"),
            ("Circle", "Shape"),
        ]
    );
}

#[test]
fn scala_import_declaration_is_an_import() {
    let l1 = outline("scala", SCALA);
    let raws: Vec<_> = l1.imports.iter().map(|i| i.raw.as_str()).collect();
    assert_eq!(raws, ["import scala.math.Pi"]);
}

#[test]
fn swift_outline_lists_its_declarations() {
    let l1 = outline("swift", SWIFT);
    for (name, kind) in [
        ("Shape", SymbolKind::Interface),
        ("Base", SymbolKind::Class),
        ("Circle", SymbolKind::Class),
        ("id", SymbolKind::Field),
        ("radius", SymbolKind::Field),
        ("index", SymbolKind::Method),
        ("init", SymbolKind::Constructor),
        ("area", SymbolKind::Method),
        ("scaled", SymbolKind::Method),
        ("make", SymbolKind::Function),
    ] {
        assert!(has(&l1, name, kind), "missing {name} as {kind:?}: {:?}", l1.symbols);
    }
}

#[test]
fn swift_calls_name_the_invoked_function_and_constructed_type() {
    let l1 = outline("swift", SWIFT);
    let calls = calls("swift", SWIFT);
    assert!(
        has(&l1, "Circle", SymbolKind::Class),
        "the call resolves to the class: {:?}",
        l1.symbols
    );
    assert_eq!(call_at(&calls, "Circle", 29).start_col, 15);
    call_at(&calls, "init", 21);
    assert_eq!(calls.iter().filter(|c| c.callee == "Circle").count(), 2, "{calls:?}");
}

#[test]
fn swift_inheritance_specifiers_are_implementations() {
    let l1 = outline("swift", SWIFT);
    assert_eq!(implementations(&l1), [("Circle", "Base"), ("Circle", "Shape")]);
}

#[test]
fn swift_import_declaration_is_an_import() {
    let l1 = outline("swift", SWIFT);
    let modules: Vec<_> = l1.imports.iter().map(|i| i.module.as_deref()).collect();
    assert_eq!(modules, [Some("Foundation")]);
}
