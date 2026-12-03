use super::l1::extract_l1;

/// `(name, is_test)` of every symbol of `source`, in outline order.
fn flags(lang: &'static str, source: &str) -> Vec<(String, bool)> {
    extract_l1(lang, source.as_bytes())
        .expect("the fixture parses")
        .symbols
        .into_iter()
        .map(|symbol| (symbol.name, symbol.scope.is_test))
        .collect()
}

fn is_test(lang: &'static str, source: &str, name: &str) -> bool {
    flags(lang, source)
        .into_iter()
        .find_map(|(found, flag)| (found == name).then_some(flag))
        .unwrap_or_else(|| panic!("no symbol `{name}`"))
}

#[test]
fn a_rust_test_attribute_marks_the_function() {
    let source = "#[test]\nfn works() {}\n\nfn helper() {}\n\n#[tokio::test]\nasync fn async_works() {}\n";
    assert!(is_test("rust", source, "works"));
    assert!(is_test("rust", source, "async_works"));
    assert!(!is_test("rust", source, "helper"));
}

#[test]
fn a_cfg_test_module_attribute_is_not_a_test_marker() {
    assert!(!is_test(
        "rust",
        "#[cfg(test)]\nfn only_in_tests() {}\n",
        "only_in_tests"
    ));
}

#[test]
fn a_java_test_annotation_marks_the_method() {
    let source = "class C {\n    @Test\n    void works() {}\n\n    @Override\n    void helper() {}\n}\n";
    assert!(is_test("java", source, "works"));
    assert!(!is_test("java", source, "helper"));
}

#[test]
fn a_python_test_function_and_test_class_are_marked() {
    let source = "def test_x():\n    pass\n\ndef helper():\n    pass\n\nclass TestThing:\n    pass\n";
    assert!(is_test("python", source, "test_x"));
    assert!(is_test("python", source, "TestThing"));
    assert!(!is_test("python", source, "helper"));
}

#[test]
fn a_go_test_function_takes_a_testing_t() {
    let source = "package p\n\nfunc TestX(t *testing.T) {}\n\nfunc Testimony() {}\n\nfunc helper() {}\n";
    assert!(is_test("go", source, "TestX"));
    assert!(!is_test("go", source, "Testimony"));
    assert!(!is_test("go", source, "helper"));
}
