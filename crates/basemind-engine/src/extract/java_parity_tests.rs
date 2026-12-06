//! Java's override `src/queries/java.scm` replaces the adapted TSLP `tags.scm` for every section
//! (ADR-0048), so it must keep everything the fallback extracted: its calls and implementations match
//! the fallback exactly, and its symbols are a superset, adding the declarations the fallback missed.

use tree_sitter::{Query, Tree};

use crate::lang::{QueryKind, extract_section, language, try_get_query, tslp_tags_adapted, with_parser};

const FIXTURE: &str = include_str!("../../../../tests/fixtures/http/spring/OwnerController.java");

/// Every `(capture name, start byte, end byte)` the query yields on the fixture, sorted.
fn captures(query: &Query, tree: &Tree) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    super::query_walk::for_each_match(query, tree.root_node(), FIXTURE.as_bytes(), |m| {
        for cap in m.captures() {
            let name = super::capture_name(query, cap.index).to_string();
            out.push((name, cap.node.start_byte(), cap.node.end_byte()));
        }
    })
    .expect("query walk");
    out.sort();
    out
}

#[test]
fn java_override_matches_what_the_tslp_fallback_extracted() {
    let adapted = tslp_tags_adapted("java").expect("TSLP ships a java tags.scm");
    let grammar = language("java").expect("java grammar");
    let tree = with_parser("java", |p| p.parse(FIXTURE, None))
        .expect("java parser")
        .expect("parse");
    for kind in [QueryKind::Symbols, QueryKind::Calls, QueryKind::Implementations] {
        let fallback_src = extract_section(&adapted, kind.name()).expect("fallback section");
        let fallback = Query::new(&grammar, &fallback_src).expect("fallback compiles");
        let ours = try_get_query("java", kind)
            .expect("override compiles")
            .expect("override section");
        let (want, got) = (captures(&fallback, &tree), captures(&ours, &tree));
        assert!(!want.is_empty(), "the fixture exercises the {} section", kind.name());
        if kind == QueryKind::Symbols {
            let missing: Vec<_> = want.iter().filter(|c| !got.contains(c)).collect();
            assert!(missing.is_empty(), "java symbols lost fallback captures: {missing:?}");
        } else {
            assert_eq!(got, want, "java {} section differs from the TSLP fallback", kind.name());
        }
    }
}

#[test]
fn java_extraction_keeps_the_fallback_counts() {
    let l1 = super::l1::extract_l1("java", FIXTURE.as_bytes()).expect("l1");
    let l2 = super::l2::extract_l2("java", FIXTURE.as_bytes()).expect("l2");
    let code: Vec<_> = l1
        .symbols
        .iter()
        .filter(|s| s.kind != super::SymbolKind::Route)
        .map(|s| (s.name.as_str(), s.kind))
        .collect();
    // 13 measured on the fixture with the TSLP fallback, before `java.scm` existed, plus the field
    // and the constructor the fallback missed.
    assert_eq!(code.len(), 15, "{code:?}");
    assert!(code.contains(&("owners", super::SymbolKind::Field)), "{code:?}");
    assert!(
        code.contains(&("OwnerController", super::SymbolKind::Constructor)),
        "{code:?}"
    );
    assert_eq!(l2.calls.len(), 13, "{:?}", l2.calls);
    assert_eq!(l1.implementations.len(), 1, "{:?}", l1.implementations);
}

/// Removing the `imports` section of `java.scm` leaves a Java outline with no import rows, so the
/// import-text form of `code refs` finds no importer; this fails then.
#[test]
fn java_outline_carries_an_import_row_per_declaration() {
    let l1 = super::l1::extract_l1("java", FIXTURE.as_bytes()).expect("l1");
    let modules: Vec<_> = l1.imports.iter().filter_map(|i| i.module.as_deref()).collect();
    assert_eq!(modules, ["java.util.List", "org.springframework.web.bind.annotation"]);
}

#[test]
fn java_static_and_wildcard_imports_keep_their_dotted_name_and_raw_text() {
    let src =
        "package p;\nimport a.b.Foo;\nimport static a.b.C.m;\nimport static a.b.C.*;\nimport a.b.*;\nclass K {}\n";
    let l1 = super::l1::extract_l1("java", src.as_bytes()).expect("l1");
    let rows: Vec<_> = l1
        .imports
        .iter()
        .map(|i| (i.module.as_deref().unwrap_or_default(), i.raw.contains("static")))
        .collect();
    assert_eq!(
        rows,
        [("a.b.Foo", false), ("a.b.C.m", true), ("a.b.C", true), ("a.b", false)]
    );
}

/// `extends` names a superclass, which is an inheritance edge as an `implements` entry is: a plain,
/// a generic, a qualified and a qualified generic base each give the subtype an implementation of
/// the base's last segment.
#[test]
fn a_java_class_extending_a_superclass_is_an_implementation() {
    let src = "package p;\n\
               class Plain extends Base {}\n\
               class Generic extends Base<String> {}\n\
               class Qualified extends pkg.Base {}\n\
               class QualifiedGeneric extends pkg.Base<String> {}\n\
               class Both extends Base implements Runnable {}\n\
               class Nothing {}\n";
    let l1 = super::l1::extract_l1("java", src.as_bytes()).expect("l1");
    let mut edges: Vec<(&str, &str)> = l1
        .implementations
        .iter()
        .map(|imp| (imp.impl_type.as_str(), imp.trait_name.as_str()))
        .collect();
    edges.sort_unstable();
    assert_eq!(
        edges,
        [
            ("Both", "Base"),
            ("Both", "Runnable"),
            ("Generic", "Base"),
            ("Plain", "Base"),
            ("Qualified", "Base"),
            ("QualifiedGeneric", "Base"),
        ]
    );
}
