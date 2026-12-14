//! The declarations and imports a Rust file records.

use super::tests::grammar_unavailable;
use super::*;

fn facts(src: &str) -> Option<FileResolvedRefs> {
    if grammar_unavailable("rust") {
        return None;
    }
    Some(resolve_stackgraph("rust", src.as_bytes()).unwrap_or_else(|| panic!("rust resolution failed for {src:?}")))
}

/// One import as `(local, specifier, imported, module_only)`.
type Import<'a> = (&'a str, &'a str, Option<&'a str>, bool);

fn import_rows(refs: &FileResolvedRefs) -> Vec<Import<'_>> {
    refs.imports
        .iter()
        .map(|import| {
            (
                import.local.as_str(),
                import.specifier.as_str(),
                import.imported.as_deref(),
                import.module_only,
            )
        })
        .collect()
}

#[test]
fn every_top_level_item_is_an_export_at_its_name() {
    let src = "fn run() {}\n\
        struct S;\n\
        enum E { A }\n\
        union U { a: u8 }\n\
        trait T {}\n\
        type Alias = S;\n\
        const C: u8 = 1;\n\
        static G: u8 = 2;\n\
        mod m { pub fn inner() {} }\n\
        macro_rules! mac { () => {} }\n\
        impl S { fn method() {} }\n\
        fn main() { fn nested() {} }\n";
    let Some(refs) = facts(src) else { return };
    let mut exports: Vec<(&str, u32)> = refs
        .exports
        .iter()
        .map(|export| (export.name.as_str(), export.name_start))
        .collect();
    exports.sort_unstable();
    let names: Vec<&str> = exports.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        ["Alias", "C", "E", "G", "S", "T", "U", "m", "mac", "main", "run"],
        "the items of the top level, none of the associated, nested or inner ones"
    );
    for (name, start) in exports {
        let at = start as usize;
        assert_eq!(&src[at..at + name.len()], name, "{name} is anchored on its name");
    }
}

#[test]
fn a_use_declaration_records_one_import_per_name_it_binds() {
    let cases: &[(&str, &[Import<'_>])] = &[
        ("use a::b::C;", &[("C", "a::b::C", Some("C"), false)]),
        ("use a;", &[("a", "a", None, false)]),
        ("use a::b as d;", &[("d", "a::b", Some("b"), false)]),
        ("use super::a;", &[("a", "super::a", Some("a"), false)]),
        (
            "use a::{b, c as d, self};",
            &[
                ("b", "a::b", Some("b"), false),
                ("d", "a::c", Some("c"), false),
                ("a", "a", None, false),
            ],
        ),
        (
            "use a::b::{self, c};",
            &[("b", "a::b", None, false), ("c", "a::b::c", Some("c"), false)],
        ),
        (
            "use a::{b::{c, d}, e};",
            &[
                ("c", "a::b::c", Some("c"), false),
                ("d", "a::b::d", Some("d"), false),
                ("e", "a::e", Some("e"), false),
            ],
        ),
        ("use a::{self as x};", &[("x", "a", None, false)]),
        ("use a::b::*;", &[("", "a::b", None, true)]),
        (
            "use a::{b::*, c};",
            &[("", "a::b", None, true), ("c", "a::c", Some("c"), false)],
        ),
        (
            "fn f() { use std::cmp::max; }",
            &[("max", "std::cmp::max", Some("max"), false)],
        ),
        ("fn f() {}", &[]),
    ];
    for (src, expected) in cases {
        let Some(refs) = facts(src) else { return };
        assert_eq!(import_rows(&refs), *expected, "{src}");
    }
}

#[test]
fn an_import_is_anchored_on_the_name_the_rules_bind() {
    let src = "use a::b::C;\nuse d::e as f;\nuse g::{self, h};\n";
    let Some(refs) = facts(src) else { return };
    let starts: Vec<(&str, u32)> = refs
        .imports
        .iter()
        .map(|import| (import.local.as_str(), import.local_start))
        .collect();
    let at = |needle: &str, from: usize| (src[from..].find(needle).expect("in source") + from) as u32;
    assert_eq!(
        starts,
        [
            ("C", at("C", 0)),
            ("f", at("f", src.find("as").expect("alias"))),
            ("g", at("self", 0)),
            ("h", at("h", src.find("{self").expect("list"))),
        ]
    );
}

#[test]
fn an_import_is_a_definition_the_uses_of_its_name_bind_to() {
    let src = "use std::cmp::max;\nfn f() -> u32 {\n    max(1, 2)\n}\n";
    let Some(refs) = facts(src) else { return };
    assert_eq!(refs.engine, Some(ResolveEngine::Stackgraph));
    let import = refs.imports.first().expect("the import");
    let call = src.rfind("max").expect("the call") as u32;
    assert!(
        refs.intra
            .iter()
            .any(|edge| edge.use_start == call && edge.def_start == import.local_start),
        "the call binds to the import: {:?}",
        refs.intra
    );
}
