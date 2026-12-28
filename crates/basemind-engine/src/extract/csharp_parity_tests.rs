//! C#'s override `src/queries/csharp.scm` replaces the adapted TSLP `tags.scm` for every section, so
//! its symbols must keep everything the fallback extracted. The fallback dropped every call and
//! base-list entry, so the calls and implementations are checked against the fixture directly.

use tree_sitter::{Query, Tree};

use super::SymbolKind;
use crate::lang::{QueryKind, extract_section, language, try_get_query, tslp_tags_adapted, with_parser};

const FIXTURE: &str = include_str!("../../../../tests/fixtures/csharp/Shapes.cs");

/// Every `(capture name, start byte, end byte)` the query yields on the fixture, sorted.
fn captures(query: &Query, tree: &Tree) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    super::query_walk::for_each_match(query, tree.root_node(), FIXTURE.as_bytes(), |m| {
        for cap in m.captures() {
            let capture = super::capture_name(query, cap.index);
            // TSLP groups these declarations as classes; the override keeps their precise kinds.
            let kind = match (capture, cap.node.kind()) {
                ("symbol.class", "struct_declaration") => "symbol.struct",
                ("symbol.class", "enum_declaration") => "symbol.enum",
                _ => capture,
            };
            out.push((kind.to_string(), cap.node.start_byte(), cap.node.end_byte()));
        }
    })
    .expect("query walk");
    out.sort();
    out
}

#[test]
fn csharp_symbols_keep_what_the_tslp_fallback_extracted() {
    let adapted = tslp_tags_adapted("csharp").expect("TSLP ships a csharp tags.scm");
    let grammar = language("csharp").expect("csharp grammar");
    let tree = with_parser("csharp", |p| p.parse(FIXTURE, None))
        .expect("csharp parser")
        .expect("parse");
    let fallback_src = extract_section(&adapted, QueryKind::Symbols.name()).expect("fallback section");
    let fallback = Query::new(&grammar, &fallback_src).expect("fallback compiles");
    let ours = try_get_query("csharp", QueryKind::Symbols)
        .expect("override compiles")
        .expect("override section");
    let (want, got) = (captures(&fallback, &tree), captures(&ours, &tree));
    assert!(!want.is_empty(), "the fixture exercises the fallback");
    let missing: Vec<_> = want.iter().filter(|c| !got.contains(c)).collect();
    assert!(missing.is_empty(), "csharp symbols lost fallback captures: {missing:?}");
}

#[test]
fn csharp_outline_lists_every_declaration_kind() {
    let l1 = super::l1::extract_l1("csharp", FIXTURE.as_bytes()).expect("l1");
    let has = |name: &str, kind: SymbolKind| l1.symbols.iter().any(|s| s.name == name && s.kind == kind);
    for (name, kind) in [
        ("Geometry.Shapes", SymbolKind::Module),
        ("IShape", SymbolKind::Interface),
        ("Circle", SymbolKind::Class),
        ("Circle", SymbolKind::Constructor),
        ("Area", SymbolKind::Method),
        ("radius", SymbolKind::Field),
        ("Point", SymbolKind::Struct),
        ("X", SymbolKind::Field),
        ("Pair", SymbolKind::Class),
        ("Color", SymbolKind::Enum),
        ("Red", SymbolKind::EnumVariant),
    ] {
        assert!(has(name, kind), "missing {name} as {kind:?}: {:?}", l1.symbols);
    }
}

#[test]
fn csharp_calls_name_the_invoked_method_and_created_class() {
    let l2 = super::l2::extract_l2("csharp", FIXTURE.as_bytes()).expect("l2");
    let callees: Vec<&str> = l2.calls.iter().map(|c| c.callee.as_str()).collect();
    for want in ["Pi", "Round", "Add", "List", "Circle"] {
        assert!(callees.contains(&want), "missing call to {want}: {callees:?}");
    }
}

#[test]
fn csharp_base_lists_are_implementations() {
    let l1 = super::l1::extract_l1("csharp", FIXTURE.as_bytes()).expect("l1");
    let mut pairs: Vec<(&str, &str)> = l1
        .implementations
        .iter()
        .map(|i| (i.impl_type.as_str(), i.trait_name.as_str()))
        .collect();
    pairs.sort();
    let want = [
        ("Circle", "Base"),
        ("Circle", "IEquatable"),
        ("Circle", "IShape"),
        ("INamed", "IShape"),
        ("Pair", "Base"),
        ("Point", "IShape"),
    ];
    assert_eq!(pairs, want, "{:?}", l1.implementations);
}

#[test]
fn csharp_using_directives_are_imports() {
    let l1 = super::l1::extract_l1("csharp", FIXTURE.as_bytes()).expect("l1");
    let raws: Vec<&str> = l1.imports.iter().map(|i| i.raw.as_str()).collect();
    assert_eq!(raws, ["using System;", "using System.Collections.Generic;"]);
}
