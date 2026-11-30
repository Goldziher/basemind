//! Uses of a class, component or generic function that are not plain calls: constructor calls, JSX
//! elements, method references and generic calls are call sites at the name they use.

use super::l2::extract_l2;

/// `(language, source, expected (callee, call text) pairs)`.
type Case = (&'static str, &'static str, &'static [(&'static str, &'static str)]);

/// `(callee, source text of the call)` for every call in `src`, in document order.
fn calls(lang: &'static str, src: &str) -> Vec<(String, String)> {
    let mut calls = extract_l2(lang, src.as_bytes()).expect("extract l2").calls;
    calls.sort_by_key(|c| c.start_byte);
    calls
        .iter()
        .map(|c| {
            (
                c.callee.clone(),
                src[c.start_byte as usize..c.end_byte as usize].to_string(),
            )
        })
        .collect()
}

fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

#[test]
fn constructor_jsx_method_reference_and_generic_uses_are_call_sites() {
    let cases: &[Case] = &[
        ("typescript", "const w = new Widget(1);\n", &[("Widget", "Widget(1)")]),
        ("tsx", "const w = new Widget(1);\n", &[("Widget", "Widget(1)")]),
        ("typescript", "const w = new ns.Widget();\n", &[("Widget", "Widget()")]),
        (
            "typescript",
            "class B extends A { constructor() { super(1); } }\n",
            &[("super", "super(1)")],
        ),
        (
            "typescript",
            "const w = new (getClass())();\n",
            &[("getClass", "getClass()")],
        ),
        ("typescript", "const s = tag`x${1}`;\n", &[("tag", "tag`x${1}`")]),
        ("tsx", "const t = <Tile />;\n", &[("Tile", "Tile />")]),
        ("tsx", "const t = <Tile a={1}>x</Tile>;\n", &[("Tile", "Tile a={1}>")]),
        ("tsx", "const t = <ui.Tile />;\n", &[("Tile", "Tile />")]),
        ("tsx", "const t = <div><span /></div>;\n", &[]),
        ("java", "class A { void f() { new Foo(1); } }\n", &[("Foo", "Foo(1)")]),
        (
            "java",
            "class A { void f() { new Foo<String>(); new Foo<>(); } }\n",
            &[("Foo", "Foo<String>()"), ("Foo", "Foo<>()")],
        ),
        (
            "java",
            "class A { void f() { new Outer.Inner(2); } }\n",
            &[("Inner", "Inner(2)")],
        ),
        (
            "java",
            "class A { void f() { run(Widget::build); } }\n",
            &[("run", "run(Widget::build)"), ("build", "build")],
        ),
        (
            "java",
            "class A { void f() { g(this::m); } }\n",
            &[("g", "g(this::m)"), ("m", "m")],
        ),
        (
            "java",
            "class A { void f() { g(Widget::new); } }\n",
            &[("g", "g(Widget::new)"), ("Widget", "Widget::new")],
        ),
        (
            "go",
            "package m\nfunc u() int { return Make[int](3) }\n",
            &[("Make", "Make[int](3)")],
        ),
        (
            "go",
            "package m\nfunc u() int { return pkg.Make[int](3) }\n",
            &[("Make", "Make[int](3)")],
        ),
        (
            "go",
            "package m\nfunc u() int { return Make[int, string](3) }\n",
            &[("Make", "Make[int, string](3)")],
        ),
    ];
    for (lang, src, want) in cases {
        assert_eq!(calls(lang, src), pairs(want), "{lang}: {src:?}");
    }
}

#[test]
fn plain_calls_are_unchanged_by_the_use_patterns() {
    let cases: &[Case] = &[
        ("typescript", "a.b(1);\nc();\n", &[("b", "b(1)"), ("c", "c()")]),
        (
            "tsx",
            "a.b(1);\nc();\nconst t = <div>{c()}</div>;\n",
            &[("b", "b(1)"), ("c", "c()"), ("c", "c()")],
        ),
        (
            "java",
            "class A { void f() { a.b(1); c(); } }\n",
            &[("b", "b(1)"), ("c", "c()")],
        ),
        (
            "go",
            "package m\nfunc u() { a.B(1); c() }\n",
            &[("B", "B(1)"), ("c", "c()")],
        ),
    ];
    for (lang, src, want) in cases {
        assert_eq!(calls(lang, src), pairs(want), "{lang}");
    }
}
