use super::*;

#[test]
fn a_short_value_is_echoed_whole() {
    assert!(matches!(bounded("src/lib.rs"), Cow::Borrowed("src/lib.rs")));
    let exact = "a".repeat(ECHO_MAX_BYTES);
    assert_eq!(bounded(&exact), exact.as_str());
}

#[test]
fn a_long_value_is_cut_with_an_ellipsis() {
    let huge = "x".repeat(1_000_000);
    let shown = bounded(&huge);
    assert_eq!(shown.len(), ECHO_MAX_BYTES + '…'.len_utf8());
    assert!(shown.starts_with(&"x".repeat(ECHO_MAX_BYTES)));
    assert!(shown.ends_with('…'));
}

#[test]
fn a_cut_lands_on_a_character_boundary() {
    for prefix in 0..4 {
        let text = format!("{}{}", "a".repeat(prefix + ECHO_MAX_BYTES - 4), "😀".repeat(100));
        let shown = bounded(&text);
        assert!(shown.ends_with('…'), "{prefix}");
        assert!(shown.len() <= ECHO_MAX_BYTES + '…'.len_utf8(), "{prefix}");
    }
    let wide = "é".repeat(1000);
    let shown = bounded(&wide);
    assert_eq!(shown.chars().filter(|c| *c == 'é').count(), ECHO_MAX_BYTES / 2);
}

#[test]
fn a_message_within_bounds_is_unchanged() {
    let message = "`code_grep`: unknown field `glob`, did you mean `path`?. Accepted fields: `pattern` (required)";
    assert_eq!(bounded_message(message.to_string()), message);
}

#[test]
fn a_long_unbroken_value_in_a_message_is_cut_and_its_context_kept() {
    let message = format!("`code_read`: no file `{}` at HEAD", "p".repeat(1_000_000));
    let shown = bounded_message(message);
    assert!(shown.starts_with("`code_read`: no file `ppp"), "{shown}");
    assert!(shown.contains("…"), "{shown}");
    assert!(shown.len() < 2 * ECHO_MAX_BYTES, "{}", shown.len());
}

#[test]
fn a_long_value_with_spaces_is_held_by_the_total_bound() {
    let message = format!("bad value: {}", "word ".repeat(1_000_000));
    let shown = bounded_message(message);
    assert!(shown.len() <= MESSAGE_MAX_BYTES + '…'.len_utf8(), "{}", shown.len());
    assert!(shown.ends_with('…'));
    assert!(shown.starts_with("bad value: word word"));
}

#[test]
fn a_debug_escaped_value_stays_bounded() {
    let value = "\u{0}\n\"".repeat(400_000);
    let shown = bounded_message(format!("`pattern` is {value:?}"));
    assert!(shown.len() <= MESSAGE_MAX_BYTES + '…'.len_utf8(), "{}", shown.len());
}
