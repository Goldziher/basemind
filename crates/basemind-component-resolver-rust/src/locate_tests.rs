use super::locate;

#[test]
fn should_point_at_the_last_character_of_the_path() {
    let source = "use crate::a::Item;\n";
    let offset = locate(source, "crate::a::Item").expect("the declaration");
    assert_eq!(&source[offset..=offset], "m");
    assert_eq!(offset, "use crate::a::Ite".len());
}

#[test]
fn should_accept_a_visibility_before_use() {
    assert_eq!(locate("pub(crate) use a::b;", "a::b"), Some("pub(crate) use a::".len()));
    assert_eq!(locate("pub use a::b as c;", "a::b"), Some("pub use a::".len()));
}

#[test]
fn should_not_match_a_longer_path() {
    assert_eq!(locate("use a::b::c;", "a::b"), None);
    assert_eq!(locate("use a::bc;", "a::b"), None);
}

#[test]
fn should_not_match_a_path_that_is_not_a_use() {
    assert_eq!(locate("let x = a::b;", "a::b"), None);
    assert_eq!(locate("reuse a::b;", "a::b"), None);
    assert_eq!(locate("use a::{b, c};", "a::b"), None);
}

#[test]
fn should_take_the_declaration_not_an_earlier_mention() {
    let source = "// a::b\nfn f() { a::b(); }\nuse a::b;\n";
    assert_eq!(locate(source, "a::b"), Some(source.len() - "b;\n".len()));
}

#[test]
fn should_land_on_a_character_boundary_for_a_non_ascii_name() {
    let source = "use a::é;\n";
    let offset = locate(source, "a::é").expect("the declaration");
    assert!(source.is_char_boundary(offset));
    assert_eq!(&source[offset..=offset + 1], "é");
}

#[test]
fn should_find_nothing_for_an_empty_or_glob_specifier() {
    assert_eq!(locate("use a::*;", "a::*"), None);
    assert_eq!(locate("use a::b;", ""), None);
}
