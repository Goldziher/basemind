use super::SymbolMetrics;
use super::l1::extract_l1;

fn metrics_of(lang: &'static str, source: &str, name: &str) -> SymbolMetrics {
    let map = extract_l1(lang, source.as_bytes()).expect("the fixture parses");
    let symbol = map
        .symbols
        .iter()
        .find(|symbol| symbol.name == name)
        .unwrap_or_else(|| panic!("no symbol `{name}`"));
    symbol.scope.metrics.expect("a function carries metrics")
}

#[test]
fn a_flat_function_and_a_nested_one_of_equal_length_differ_in_complexity() {
    let flat = "def flat(a):\n    x = 1\n    y = 2\n    z = 3\n    w = 4\n    return x\n";
    let deep = "def deep(a):\n    if a:\n        if a:\n            if a:\n                return 1\n    return 2\n";
    let (flat, deep) = (metrics_of("python", flat, "flat"), metrics_of("python", deep, "deep"));
    assert_eq!(flat.lines, deep.lines);
    assert_eq!((flat.cyclomatic, flat.max_nesting), (1, 0));
    assert_eq!((deep.cyclomatic, deep.max_nesting), (4, 3));
}

#[test]
fn short_circuit_operators_and_else_if_add_paths_but_an_else_if_adds_no_depth() {
    let source = "fn g(a: bool, b: bool) -> bool {\n    if a && b {\n        true\n    } else if a || b {\n        false\n    } else {\n        true\n    }\n}\n";
    let metrics = metrics_of("rust", source, "g");
    assert_eq!(metrics.params, 2);
    assert_eq!(metrics.lines, 9);
    assert_eq!(metrics.cyclomatic, 5);
    assert_eq!(metrics.max_nesting, 1);
}

#[test]
fn a_nested_function_is_measured_on_its_own() {
    let source = "fn outer() {\n    fn inner(x: bool) {\n        if x {}\n    }\n}\n";
    assert_eq!(metrics_of("rust", source, "outer").cyclomatic, 1);
    assert_eq!(metrics_of("rust", source, "inner").cyclomatic, 2);
}

#[test]
fn a_type_has_no_metrics() {
    let map = extract_l1("rust", b"struct S;\n").expect("parses");
    assert!(map.symbols.iter().all(|symbol| symbol.scope.metrics.is_none()));
}
