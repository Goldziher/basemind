use super::*;
use crate::extract::RationaleKind;

/// The pruned walk counts exactly what a walk of every node counts.
#[test]
fn error_count_matches_a_walk_of_every_node() {
    fn every_node(root: Node) -> u32 {
        let mut cursor = root.walk();
        let mut stack = vec![root];
        let mut count = 0;
        while let Some(node) = stack.pop() {
            count += u32::from(node.is_error() || node.is_missing());
            stack.extend(node.children(&mut cursor));
        }
        count
    }
    let src = b"fn ok() {}\nfn a( { let = ; }\nstruct S { x: }\nfn b() { if { }\nfn ok2() -> u8 { 1 }\n";
    let tree = crate::lang::with_parser("rust", |p| p.parse(src, None))
        .expect("rust grammar")
        .expect("parse");
    let root = tree.root_node();
    assert!(every_node(root) >= 2, "the fixture must contain several error markers");
    assert_eq!(count_error_nodes(root), every_node(root));
}

#[test]
fn extract_implementation_rust_trait_impl() {
    let src = br#"
trait Drawable {
fn draw(&self);
}

struct Beta {
x: i32,
}

impl Drawable for Beta {
fn draw(&self) {}
}
"#;
    let map = extract_l1("rust", src).expect("extract");
    let impls = &map.implementations;
    assert!(!impls.is_empty(), "expected at least one Implementation; got none");
    let found = impls
        .iter()
        .find(|i| i.trait_name == "Drawable" && i.impl_type == "Beta");
    assert!(
        found.is_some(),
        "expected Implementation {{ trait_name: \"Drawable\", impl_type: \"Beta\" }}; got {impls:?}"
    );
}

#[test]
fn extract_basic_rust() {
    let src = br#"
pub fn hello() {}

pub struct Foo {
x: i32,
}

use std::collections::HashMap;

const N: u32 = 42;
"#;
    let map = extract_l1("rust", src).expect("extract");
    let names: Vec<&str> = map.symbols.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"hello"));
    assert!(names.contains(&"Foo"));
    assert!(names.contains(&"N"));
    assert!(!map.imports.is_empty(), "expected at least one import");
    assert!(!map.had_errors, "clean source must not flag errors");
    assert_eq!(map.error_count, 0);
}

#[test]
fn python_signature_stops_at_the_body_instead_of_the_first_brace() {
    let src = b"def handler(context, key):\n    data = {\"a\": 1}\n    return data\n";
    let map = extract_l1("python", src).expect("extract");
    let sig = map
        .symbols
        .iter()
        .find(|s| s.name == "handler")
        .and_then(|s| s.signature.as_deref())
        .expect("handler signature");
    assert_eq!(sig, "def handler(context, key):");
}

#[test]
fn extract_recovers_from_syntax_errors() {
    let src = br#"
pub fn good_one() {}

pub fn broken( {
let x = ;
}

pub fn good_two() {}
"#;
    let map = extract_l1("rust", src).expect("extract should not fail on partial parse");
    assert!(map.had_errors, "had_errors should be true for syntax errors");
    assert!(
        map.error_count > 0,
        "error_count should be > 0; got {}",
        map.error_count
    );
    let names: Vec<&str> = map.symbols.iter().map(|s| s.name.as_str()).collect();
    assert!(
        names.contains(&"good_one") || names.contains(&"good_two"),
        "at least one well-formed sibling symbol should be recovered; got {names:?}"
    );
}

#[test]
fn extract_rationale_markers_and_citations_from_rust_comments() {
    let src = br#"
// WHY: keep the lock tight
pub fn locked() {}

// TODO: refactor
pub fn old() {}

pub fn danger() {
// SAFETY: ptr is valid
let _x = 1;
}

// see ADR-1 and RFC-2119
pub fn cited() {}
"#;
    let map = extract_l1("rust", src).expect("extract");
    let rationale = &map.rationale;
    assert_eq!(rationale.len(), 4, "expected 4 rationale records; got {rationale:?}");

    let why = rationale
        .iter()
        .find(|r| r.kind == RationaleKind::Why)
        .expect("why record");
    assert_eq!(why.text, "keep the lock tight");
    assert!(why.citations.is_empty());

    let todo = rationale
        .iter()
        .find(|r| r.kind == RationaleKind::Todo)
        .expect("todo record");
    assert_eq!(todo.text, "refactor");

    let safety = rationale
        .iter()
        .find(|r| r.kind == RationaleKind::Safety)
        .expect("safety record");
    assert_eq!(safety.text, "ptr is valid");

    let cited = rationale
        .iter()
        .find(|r| r.citations.contains(&"ADR-0001".to_string()))
        .expect("cited record");
    assert_eq!(cited.kind, RationaleKind::Note);
    assert_eq!(cited.text, "see ADR-1 and RFC-2119");
    assert_eq!(cited.citations, vec!["ADR-0001".to_string(), "RFC-2119".to_string()]);
}

#[test]
fn extract_rationale_from_block_comment_rust() {
    let src = br#"
/**
 * WHY: keep the lock tight; see ADR-0001
 */
pub fn locked() {}
"#;
    let map = extract_l1("rust", src).expect("extract");
    let rationale = &map.rationale;
    let record = rationale
        .iter()
        .find(|r| r.kind == RationaleKind::Why)
        .expect("expected a WHY record from the block comment");
    assert_eq!(record.text, "keep the lock tight; see ADR-0001");
    assert_eq!(record.citations, vec!["ADR-0001".to_string()]);
}

#[test]
fn extract_symbol_when_tslp_pattern_leads_with_doc_capture() {
    let src = b"# adds two numbers\ndef add(a, b)\n  a + b\nend\n";
    let Ok(map) = extract_l1("ruby", src) else {
        return;
    };
    let names: Vec<&str> = map.symbols.iter().map(|s| s.name.as_str()).collect();
    assert!(
        names.contains(&"add"),
        "the commented Ruby method `add` must be extracted despite the leading @doc capture; got {names:?}"
    );
}

fn names_of(map: &FileMapL1) -> Vec<&str> {
    map.symbols.iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn python_local_bindings_are_dropped_and_nested_definitions_kept() {
    let src = b"LIMIT = 3\n\nclass A:\n    field = 1\n    def m(self):\n        inner = 2\n        return inner\n\ndef f():\n    local = 1\n    def nested():\n        pass\n    return local\n";
    let map = extract_l1("python", src).expect("extract");
    let names = names_of(&map);
    for want in ["LIMIT", "A", "field", "m", "f"] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    for bad in ["inner", "local"] {
        assert!(!names.contains(&bad), "{bad} must be excluded: {names:?}");
    }
    let nested = map
        .symbols
        .iter()
        .find(|symbol| symbol.name == "nested")
        .expect("a nested def is a definition");
    let f = map.symbols.iter().position(|symbol| symbol.name == "f").expect("f");
    assert_eq!(nested.scope.container, Some(f as u32), "nested sits under f");
}

#[test]
fn javascript_local_bindings_are_dropped_and_nested_definitions_kept() {
    let src = b"const TOP = 1;\nfunction f() { const a = 1; function g() {} const h = () => 1; return a; }\nclass C { m() { const b = 2; return b; } }\nconst arrow = () => { const c = 3; return c; };\n";
    let map = extract_l1("javascript", src).expect("extract");
    let names = names_of(&map);
    for want in ["TOP", "f", "C", "m", "arrow"] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    for bad in ["a", "b", "c"] {
        assert!(!names.contains(&bad), "{bad} must be excluded: {names:?}");
    }
    for kept in ["g", "h"] {
        assert!(names.contains(&kept), "a nested function is a definition: {names:?}");
    }
    let f = map.symbols.iter().position(|symbol| symbol.name == "f").expect("f");
    let g = map.symbols.iter().position(|symbol| symbol.name == "g").expect("g");
    assert_eq!(map.symbols[g].scope.container, Some(f as u32), "g sits under f");
}

#[test]
fn typescript_function_locals_are_not_symbols() {
    let src = b"export const TOP: number = 1;\nexport function f(): void { const a = 1; }\nexport class C { x = 1; m(): void { const b = 2; } }\n";
    let map = extract_l1("typescript", src).expect("extract");
    let names = names_of(&map);
    for want in ["TOP", "f", "C", "m"] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    for bad in ["a", "b"] {
        assert!(!names.contains(&bad), "{bad} must be excluded: {names:?}");
    }
}

#[test]
fn rust_function_locals_are_not_symbols() {
    let src = b"const TOP: u32 = 1;\nstruct S { f: u32 }\nimpl S { fn m(&self) { const LOCAL: u32 = 2; fn inner() {} } }\nfn free() { let x = 1; fn nested() {} }\n";
    let map = extract_l1("rust", src).expect("extract");
    let names = names_of(&map);
    for want in ["TOP", "S", "m", "free", "inner", "nested"] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    for bad in ["LOCAL", "x"] {
        assert!(!names.contains(&bad), "{bad} must be excluded: {names:?}");
    }
}

#[test]
fn go_function_locals_are_not_symbols() {
    let src = b"package p\n\nvar Top = 1\n\nfunc F() {\n\tvar local = 2\n\t_ = local\n}\n\nfunc (s S) M() {\n\tconst c = 3\n}\n\ntype S struct{}\n";
    let map = extract_l1("go", src).expect("extract");
    let names = names_of(&map);
    for want in ["Top", "F", "M", "S"] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    for bad in ["local", "c"] {
        assert!(!names.contains(&bad), "{bad} must be excluded: {names:?}");
    }
}

#[test]
fn java_function_locals_are_not_symbols() {
    let src = b"class A {\n  int field = 1;\n  void m() { int local = 2; }\n}\n";
    let map = extract_l1("java", src).expect("extract");
    let names = names_of(&map);
    assert!(names.contains(&"A") && names.contains(&"m"), "{names:?}");
    assert!(!names.contains(&"local"), "{names:?}");
}

#[test]
fn c_function_locals_are_not_symbols() {
    let src = b"int top = 1;\nint f(void) { int local = 2; return local; }\nchar *g(void) { return 0; }\n";
    let _ = crate::lang::ensure_grammars();
    if !matches!(crate::lang::try_get_combined_l1_query("c"), Ok(Some(_))) {
        crate::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            "the c grammar or its symbol query is unavailable",
        );
        return;
    }
    let map = extract_l1("c", src).expect("extract");
    let names = names_of(&map);
    assert!(names.contains(&"f") && names.contains(&"g"), "{names:?}");
    assert!(!names.contains(&"local"), "{names:?}");
}

#[test]
fn const_signatures_keep_the_name_and_cap_length() {
    let long = "x".repeat(300);
    let src = format!("MAX_RETRIES = 3\nBIG = make({long})\n");
    let map = extract_l1("python", src.as_bytes()).expect("extract");
    let sig = |n: &str| {
        map.symbols
            .iter()
            .find(|s| s.name == n)
            .and_then(|s| s.signature.clone())
            .unwrap_or_default()
    };
    assert_eq!(sig("MAX_RETRIES"), "const MAX_RETRIES = 3");
    assert!(
        sig("BIG").chars().count() <= VALUE_SIGNATURE_MAX_CHARS + 1,
        "{}",
        sig("BIG")
    );
}

#[test]
fn a_nested_definition_is_kept_as_its_container_s_child() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("rust", "fn outer() { fn inner() {} }", "outer", "inner"),
        (
            "python",
            "def outer():\n    def inner():\n        pass\n",
            "outer",
            "inner",
        ),
        (
            "javascript",
            "function outer() { function inner() {} }",
            "outer",
            "inner",
        ),
        (
            "typescript",
            "function outer(): void { function inner(): void {} }",
            "outer",
            "inner",
        ),
        (
            "tsx",
            "function outer() { function inner() {} return null; }",
            "outer",
            "inner",
        ),
        ("java", "class O { void outer() { class Inner { } } }", "outer", "Inner"),
        ("c", "void outer(void) { struct Inner { int x; }; }", "outer", "Inner"),
        ("cpp", "void outer() { class Inner { void m(); }; }", "outer", "Inner"),
        (
            "csharp",
            "class O { void Outer() { void Inner() { } } }",
            "Outer",
            "Inner",
        ),
        (
            "go",
            "package p\nfunc outer() { type Inner struct{} }\n",
            "outer",
            "Inner",
        ),
        (
            "starlark",
            "def outer():\n    def inner():\n        pass\n",
            "outer",
            "inner",
        ),
        ("bash", "outer() { inner() { :; }; }", "outer", "inner"),
    ];
    for (lang, source, outer, inner) in cases {
        let map = extract_l1(lang, source.as_bytes()).unwrap_or_else(|error| panic!("{lang}: {error}"));
        let at = |name: &str| {
            map.symbols
                .iter()
                .position(|symbol| symbol.name == name)
                .unwrap_or_else(|| panic!("{lang}: `{name}` missing from {:?}", names_of(&map)))
        };
        let (outer_at, inner_at) = (at(outer), at(inner));
        assert_eq!(
            map.symbols[inner_at].scope.container,
            Some(outer_at as u32),
            "{lang}: `{inner}` must sit under `{outer}`"
        );
        assert!(
            !map.symbols[inner_at].scope.exported,
            "{lang}: a nested definition is not exported"
        );
    }
}

#[test]
fn exported_follows_each_language_s_visibility() {
    let cases: &[(&str, &str, &str, bool)] = &[
        ("rust", "pub fn open() {}\nfn closed() {}\n", "open", true),
        ("rust", "pub fn open() {}\nfn closed() {}\n", "closed", false),
        ("rust", "pub(crate) fn inside() {}\n", "inside", false),
        (
            "python",
            "def open():\n    pass\n\ndef _closed():\n    pass\n",
            "open",
            true,
        ),
        (
            "python",
            "def open():\n    pass\n\ndef _closed():\n    pass\n",
            "_closed",
            false,
        ),
        (
            "javascript",
            "export function open() {}\nfunction closed() {}\n",
            "open",
            true,
        ),
        (
            "javascript",
            "export function open() {}\nfunction closed() {}\n",
            "closed",
            false,
        ),
        ("typescript", "export class Open {}\nclass Closed {}\n", "Open", true),
        ("typescript", "export class Open {}\nclass Closed {}\n", "Closed", false),
        ("go", "package p\n\nfunc Open() {}\nfunc closed() {}\n", "Open", true),
        ("go", "package p\n\nfunc Open() {}\nfunc closed() {}\n", "closed", false),
        (
            "java",
            "public class O { public void open() {} void closed() {} }",
            "open",
            true,
        ),
        (
            "java",
            "public class O { public void open() {} void closed() {} }",
            "closed",
            false,
        ),
        (
            "csharp",
            "public class O { public void Open() {} void Closed() {} }",
            "Open",
            true,
        ),
        (
            "csharp",
            "public class O { public void Open() {} void Closed() {} }",
            "Closed",
            false,
        ),
        (
            "c",
            "static int hidden(void) { return 1; }\nint open(void) { return 2; }\n",
            "hidden",
            false,
        ),
        (
            "c",
            "static int hidden(void) { return 1; }\nint open(void) { return 2; }\n",
            "open",
            true,
        ),
        (
            "cpp",
            "static int hidden() { return 1; }\nint open() { return 2; }\n",
            "hidden",
            false,
        ),
        (
            "cpp",
            "class C { private: void p() {} protected: void q() {} public: void r() {} };\n",
            "p",
            false,
        ),
        (
            "cpp",
            "class C { private: void p() {} protected: void q() {} public: void r() {} };\n",
            "q",
            false,
        ),
        (
            "cpp",
            "class C { private: void p() {} protected: void q() {} public: void r() {} };\n",
            "r",
            true,
        ),
        (
            "typescript",
            "class C { private x = 1; protected y = 2; z = 3; }\n",
            "x",
            false,
        ),
        (
            "typescript",
            "class C { private x = 1; protected y = 2; z = 3; }\n",
            "y",
            false,
        ),
        (
            "typescript",
            "class C { private x = 1; protected y = 2; z = 3; }\n",
            "z",
            true,
        ),
        ("typescript", "const foo = 1;\nexport { foo };\n", "foo", true),
        ("typescript", "function f() {}\nexport default f;\n", "f", true),
        ("typescript", "const foo = 1;\nexport { foo as bar };\n", "foo", true),
    ];
    for (lang, source, name, want) in cases {
        let map = extract_l1(lang, source.as_bytes()).unwrap_or_else(|error| panic!("{lang}: {error}"));
        let symbol = map
            .symbols
            .iter()
            .find(|symbol| symbol.name == *name)
            .unwrap_or_else(|| panic!("{lang}: `{name}` missing from {:?}", names_of(&map)));
        assert_eq!(symbol.scope.exported, *want, "{lang}: `{name}`");
    }
}

/// A message nested in another is kept, under the outer message's container.
#[test]
fn a_nested_proto_message_sits_under_its_outer_message() {
    let map = extract_l1("proto", b"message Outer {\n  message Inner { int32 x = 1; }\n}\n").expect("extract");
    let at = |name: &str| {
        map.symbols
            .iter()
            .position(|symbol| symbol.name == name)
            .unwrap_or_else(|| panic!("`{name}` missing from {:?}", names_of(&map)))
    };
    assert_eq!(
        map.symbols[at("Inner")].scope.container,
        Some(at("Outer") as u32),
        "{:?}",
        names_of(&map)
    );
}

/// HCL and SCSS grammars allow nested blocks, but their queries index top-level declarations only,
/// so there is no nested definition to assert. Proto nests and is covered above.
#[test]
fn hcl_and_scss_index_top_level_declarations_only() {
    let hcl = extract_l1("hcl", b"resource \"a\" \"b\" {\n  nested {\n    x = 1\n  }\n}\n").expect("hcl");
    assert_eq!(names_of(&hcl), ["b"], "a nested HCL block is not indexed");

    let scss = extract_l1("scss", b"%outer {\n  .inner { color: red; }\n}\n").expect("scss");
    assert_eq!(names_of(&scss), ["%outer"], "a nested SCSS rule set is not indexed");
}
