use super::identifiers;

fn words(source: &str) -> Vec<&str> {
    identifiers(source).into_iter().map(|range| &source[range]).collect()
}

#[test]
fn should_find_the_identifiers_of_code_and_skip_keywords() {
    assert_eq!(
        words("pub fn run(item: Item) -> Option<u32> { let x = item.value; x }"),
        ["run", "item", "Item", "Option", "u32", "x", "item", "value", "x"]
    );
}

#[test]
fn should_report_byte_offsets() {
    let source = "use crate::b::Item;";
    assert_eq!(identifiers(source), [11..12, 14..18]);
}

#[test]
fn should_skip_comments_and_strings() {
    let source = "// fn hidden\nlet a = \"not_this\"; /* nor /* nested */ that */ b";
    assert_eq!(words(source), ["a", "b"]);
}

#[test]
fn should_skip_an_escaped_quote_inside_a_string() {
    assert_eq!(words(r#"let a = "q\" still_string"; b"#), ["a", "b"]);
}

#[test]
fn should_skip_raw_and_byte_strings() {
    assert_eq!(
        words(r###"a(r#"one "two" three"#, b"four", br"five", c)"###),
        ["a", "c"]
    );
}

#[test]
fn should_tell_a_char_literal_from_a_lifetime() {
    let source = "fn f<'a>(x: &'a str) -> char { 'z' } fn g(y: &'static str) { '\\'' ; '\\n'; w }";
    assert_eq!(words(source), ["f", "x", "str", "char", "g", "y", "str", "w"]);
}

#[test]
fn should_skip_numbers_with_suffixes_and_ranges() {
    assert_eq!(words("let n = 0xFFu8 + 1.5e3 + a[0..len];"), ["n", "a", "len"]);
}

#[test]
fn should_keep_non_ascii_identifiers_whole() {
    assert_eq!(words("let größe = 1;"), ["größe"]);
}

#[test]
fn should_not_panic_on_truncated_input() {
    for source in ["\"open", "/* open", "'", "'\\", "r#\"open", "b", "let x = '"] {
        let _ = identifiers(source);
    }
}
