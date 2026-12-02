use super::l1::extract_l1;
use super::symbol_id::symbol_ids;
use super::{FileMapL1, Symbol};

fn outline(lang: &'static str, source: &str) -> FileMapL1 {
    extract_l1(lang, source.as_bytes()).expect("the fixture parses")
}

fn named<'a>(map: &'a FileMapL1, name: &str) -> Vec<(usize, &'a Symbol)> {
    map.symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| symbol.name == name)
        .collect()
}

/// The id of the only symbol called `name`.
fn id_of(lang: &'static str, source: &str, name: &str) -> String {
    let map = outline(lang, source);
    let ids = symbol_ids(&map.language, &map.symbols);
    let found = named(&map, name);
    assert_eq!(found.len(), 1, "exactly one `{name}` in {source:?}");
    ids[found[0].0].clone()
}

#[test]
fn same_named_methods_in_different_types_have_different_qualified_names_and_ids() {
    let map = outline(
        "rust",
        "struct A;\nstruct B;\nimpl A { fn save(&self) {} }\nimpl B { fn save(&self) {} }\n",
    );
    let ids = symbol_ids(&map.language, &map.symbols);
    let saves = named(&map, "save");
    assert_eq!(saves.len(), 2);
    let qualified: Vec<_> = saves
        .iter()
        .map(|(_, symbol)| symbol.scope.qualified_name.as_deref())
        .collect();
    assert_eq!(qualified, [Some("A::save"), Some("B::save")]);
    assert_ne!(ids[saves[0].0], ids[saves[1].0]);
}

#[test]
fn a_method_records_the_index_of_its_container() {
    let map = outline("python", "class C:\n    def m(self):\n        pass\n");
    let class = named(&map, "C")[0].0;
    let method = named(&map, "m")[0].1;
    assert_eq!(method.scope.container, Some(class as u32));
    assert_eq!(method.scope.qualified_name.as_deref(), Some("C.m"));
    assert_eq!(map.symbols[class].scope.container, None);
}

#[test]
fn renaming_a_parameter_keeps_the_id_and_changing_its_type_changes_it() {
    let base = id_of("rust", "fn f(a: i32) -> i32 { a }\n", "f");
    assert_eq!(base, id_of("rust", "fn f(renamed: i32) -> i32 { renamed }\n", "f"));
    assert_ne!(base, id_of("rust", "fn f(a: u8) -> i32 { 0 }\n", "f"));
}

#[test]
fn a_java_parameter_type_counts_and_its_name_does_not() {
    let wrap = |params: &str| format!("class C {{ void f({params}) {{}} }}\n");
    let base = id_of("java", &wrap("int a"), "f");
    assert_eq!(base, id_of("java", &wrap("int renamed"), "f"));
    assert_ne!(base, id_of("java", &wrap("long a"), "f"));
}

#[test]
fn a_dynamic_language_counts_parameters() {
    let base = id_of("python", "def f(a):\n    pass\n", "f");
    assert_eq!(base, id_of("python", "def f(b):\n    pass\n", "f"));
    assert_ne!(base, id_of("python", "def f(a, b):\n    pass\n", "f"));
}

#[test]
fn symbols_with_an_equal_key_get_different_ids() {
    let map = outline("python", "def f(a):\n    pass\n\ndef f(b):\n    pass\n");
    let ids = symbol_ids(&map.language, &map.symbols);
    let both = named(&map, "f");
    assert_eq!(both.len(), 2);
    assert_ne!(ids[both[0].0], ids[both[1].0]);
}

#[test]
fn an_id_is_32_hex_characters_and_the_same_on_every_extraction() {
    let source = "def f(a):\n    pass\n";
    let id = id_of("python", source, "f");
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(id, id_of("python", source, "f"));
}

#[test]
fn the_span_of_a_decorated_python_function_starts_at_its_decorator() {
    let map = outline("python", "@decorator\ndef f():\n    pass\n");
    let f = named(&map, "f")[0].1;
    assert_eq!(f.start_row, 1);
    assert_eq!((f.scope.span_start_row, f.scope.span_start_col), (0, 0));
    assert_eq!((f.scope.end_row, f.scope.end_col), (2, 8));
}

#[test]
fn the_span_of_a_rust_function_starts_at_its_attribute() {
    let map = outline("rust", "#[test]\nfn t() {}\n");
    let t = named(&map, "t")[0].1;
    assert_eq!(t.start_row, 1);
    assert_eq!(t.scope.span_start_row, 0);
    assert_eq!((t.scope.end_row, t.scope.end_col), (1, 9));
}

#[test]
fn sql_tables_of_one_name_in_different_schemas_are_separate_symbols() {
    let map = outline(
        "sql",
        "CREATE TABLE a.users (id int);\nCREATE TABLE b.users (id int);\nCREATE TABLE users (id int);\n",
    );
    let ids = symbol_ids(&map.language, &map.symbols);
    let users = named(&map, "users");
    assert_eq!(users.len(), 3);
    let mut qualified: Vec<_> = users
        .iter()
        .map(|(_, symbol)| symbol.scope.qualified_name.clone().expect("qualified"))
        .collect();
    qualified.sort();
    assert_eq!(qualified, ["a.users", "b.users", "users"]);
    let mut distinct: Vec<_> = users.iter().map(|(at, _)| ids[*at].clone()).collect();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 3);
}
