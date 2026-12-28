//! C and C++ override queries (`src/queries/c.scm`, `src/queries/cpp.scm`) replace the adapted TSLP
//! `tags.scm` fallback for every section, so they must keep the fallback's declaration coverage
//! and add what it lacks: macros, `#include` imports, call sites and (C++) base classes.

use tree_sitter::{Query, Tree};

use crate::lang::{QueryKind, extract_section, language, try_get_query, tslp_tags_adapted, with_parser};

const C_FIXTURE: &str = r#"#include "util.h"
#include <stdio.h>

#define MAX_ITEMS 8
#define SQUARE(x) ((x) * (x))

struct point { int x; int y; };
union value { int i; float f; };
enum color { RED, GREEN };
typedef unsigned long size_type;

struct ops { void (*run)(int); };

int helper(int n);

int main(void) {
    struct ops o;
    o.run(1);
    printf("%d", helper(SQUARE(2)));
    return 0;
}
"#;

const CPP_FIXTURE: &str = r#"#include "shape.hpp"
#include <vector>

#define AREA(w, h) ((w) * (h))

namespace geo {

using Id = int;

class Shape {
public:
    virtual ~Shape();
    virtual double area() const = 0;
    bool operator==(const Shape& other) const;
};

class Circle : public Shape, private Named, public base::Tagged, Mixin<int> {
public:
    double area() const override;
};

struct Square : Shape {};

double Circle::area() const { return helper(2) + util::scale(3.0); }

Shape::~Shape() {}

}  // namespace geo

int run(geo::Circle* c) {
    auto v = std::make_unique<geo::Circle>();
    c->area();
    v.get();
    geo::util::deep(1);
    convert<int>(2.0);
    new geo::Circle();
    return new_one(new Widget(1));
}
"#;

/// Every `(capture name, start byte, end byte)` the query yields on `source`, sorted.
fn captures(lang: &str, query: &Query, tree: &Tree, source: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    super::query_walk::for_each_match(query, tree.root_node(), source.as_bytes(), |m| {
        for cap in m.captures() {
            let capture = super::capture_name(query, cap.index);
            let mut node = cap.node;
            // The C override keeps the existing enum type tag and labels its members precisely.
            let kind = match (lang, capture, node.kind()) {
                ("c", "symbol.enum", "enum_specifier") => "symbol.type",
                ("c", "symbol.constant", "enumerator") => "symbol.enum_variant",
                _ => capture,
            };
            // TSLP tags C function definitions, while our query tags their declarators. Compare
            // their name spans so the choice of tag node does not mask a missing function.
            if lang == "c" && kind == "symbol.function" {
                node = m
                    .captures()
                    .iter()
                    .find(|c| super::capture_name(query, c.index) == "symbol.name")
                    .expect("a function tag has a name")
                    .node;
            }
            out.push((kind.to_string(), node.start_byte(), node.end_byte()));
        }
    })
    .expect("query walk");
    out.sort();
    out
}

/// Whether the grammar and its adapted fallback are available; otherwise the test is skipped.
fn grammar_available(lang: &'static str) -> bool {
    let _ = crate::lang::ensure_grammars();
    let available = language(lang).is_ok() && tslp_tags_adapted(lang).is_some();
    if !available {
        crate::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            "the c-family grammar or its tags query is unavailable",
        );
    }
    available
}

fn assert_symbols_keep_the_fallback(lang: &'static str, source: &str) {
    if !grammar_available(lang) {
        return;
    }
    let adapted = tslp_tags_adapted(lang).expect("TSLP ships a tags.scm");
    let grammar = language(lang).expect("grammar");
    let tree = with_parser(lang, |p| p.parse(source, None))
        .expect("parser")
        .expect("parse");
    let fallback_src = extract_section(&adapted, QueryKind::Symbols.name()).expect("fallback section");
    let fallback = Query::new(&grammar, &fallback_src).expect("fallback compiles");
    let ours = try_get_query(lang, QueryKind::Symbols)
        .expect("override compiles")
        .expect("override section");
    let definitions = |q: &Query| -> Vec<_> {
        captures(lang, q, &tree, source)
            .into_iter()
            .filter(|(name, ..)| name.starts_with("symbol."))
            .collect()
    };
    let (want, got) = (definitions(&fallback), definitions(&ours));
    assert!(!want.is_empty(), "the {lang} fixture exercises the fallback");
    let missing: Vec<_> = want.iter().filter(|c| !got.contains(c)).collect();
    assert!(missing.is_empty(), "{lang} symbols lost fallback captures: {missing:?}");
}

#[test]
fn c_symbols_keep_what_the_fallback_extracted() {
    assert_symbols_keep_the_fallback("c", C_FIXTURE);
}

#[test]
fn cpp_symbols_keep_what_the_fallback_extracted() {
    assert_symbols_keep_the_fallback("cpp", CPP_FIXTURE);
}

fn symbol_names(lang: &'static str, source: &str) -> Vec<(String, super::SymbolKind)> {
    let l1 = super::l1::extract_l1(lang, source.as_bytes()).expect("l1");
    let mut out: Vec<_> = l1.symbols.iter().map(|s| (s.name.clone(), s.kind)).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn callees(lang: &'static str, source: &str) -> Vec<String> {
    let l2 = super::l2::extract_l2(lang, source.as_bytes()).expect("l2");
    let mut out: Vec<_> = l2.calls.iter().map(|c| c.callee.clone()).collect();
    out.sort();
    out
}

fn import_modules(lang: &'static str, source: &str) -> Vec<Option<String>> {
    let l1 = super::l1::extract_l1(lang, source.as_bytes()).expect("l1");
    l1.imports.iter().map(|i| i.module.clone()).collect()
}

fn strings(rows: &[&str]) -> Vec<String> {
    rows.iter().map(|s| s.to_string()).collect()
}

#[test]
fn c_extraction_yields_macros_includes_and_calls() {
    if !grammar_available("c") {
        return;
    }
    let symbols = symbol_names("c", C_FIXTURE);
    for (name, kind) in [
        ("MAX_ITEMS", super::SymbolKind::Macro),
        ("SQUARE", super::SymbolKind::Macro),
        ("main", super::SymbolKind::Function),
        ("point", super::SymbolKind::Class),
        ("value", super::SymbolKind::Class),
        ("color", super::SymbolKind::Type),
        ("RED", super::SymbolKind::EnumVariant),
        ("GREEN", super::SymbolKind::EnumVariant),
    ] {
        assert!(symbols.contains(&(name.to_string(), kind)), "{name}: {symbols:?}");
    }
    assert_eq!(
        import_modules("c", C_FIXTURE),
        [Some("\"util.h\"".to_string()), Some("<stdio.h>".to_string())]
    );
    assert_eq!(callees("c", C_FIXTURE), strings(&["SQUARE", "helper", "printf", "run"]));
    assert!(
        super::l1::extract_l1("c", C_FIXTURE.as_bytes())
            .expect("l1")
            .implementations
            .is_empty()
    );
}

#[test]
fn cpp_extraction_yields_namespaces_includes_calls_and_bases() {
    if !grammar_available("cpp") {
        return;
    }
    let symbols = symbol_names("cpp", CPP_FIXTURE);
    for (name, kind) in [
        ("geo", super::SymbolKind::Namespace),
        ("Id", super::SymbolKind::Type),
        ("Shape", super::SymbolKind::Class),
        ("Circle", super::SymbolKind::Class),
        ("Square", super::SymbolKind::Class),
        ("AREA", super::SymbolKind::Macro),
        ("~Shape", super::SymbolKind::Method),
        ("run", super::SymbolKind::Function),
    ] {
        assert!(symbols.contains(&(name.to_string(), kind)), "{name}: {symbols:?}");
    }
    assert_eq!(
        import_modules("cpp", CPP_FIXTURE),
        [Some("\"shape.hpp\"".to_string()), Some("<vector>".to_string())]
    );
    let calls = callees("cpp", CPP_FIXTURE);
    for expected in [
        "helper",
        "scale",
        "make_unique",
        "area",
        "get",
        "deep",
        "convert",
        "Widget",
    ] {
        assert!(calls.contains(&expected.to_string()), "{expected}: {calls:?}");
    }
    let mut bases: Vec<_> = super::l1::extract_l1("cpp", CPP_FIXTURE.as_bytes())
        .expect("l1")
        .implementations
        .into_iter()
        .map(|i| (i.impl_type, i.trait_name))
        .collect();
    bases.sort();
    let want: Vec<_> = [
        ("Circle", "Mixin"),
        ("Circle", "Named"),
        ("Circle", "Shape"),
        ("Circle", "Tagged"),
        ("Square", "Shape"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(bases, want);
}
