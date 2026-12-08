//! Properties of the glob rules, the config parser and the digests, over inputs the config schema
//! never promised to see.

use proptest::prelude::*;

use super::*;

/// A config document: the schema tag, a table or two with keys and values of the shapes the schema
/// knows, and noise.
fn document() -> impl Strategy<Value = String> {
    let line = prop_oneof![
        Just("$schema = \"v1\"".to_string()),
        Just("[scan]".to_string()),
        Just("[documents]".to_string()),
        Just("[code_search]".to_string()),
        Just("[languages.rust]".to_string()),
        "include = \\[(\"[a-z*/{},!.\\[\\]]{0,10}\"(, )?){0,3}\\]",
        "exclude = \\[(\"[a-z*/{},!.\\[\\]]{0,10}\"(, )?){0,3}\\]",
        "[a-z_]{1,16} = (true|false|-?[0-9]{1,6}|\"[a-z]{0,8}\")",
        "(?s).{0,24}",
    ];
    prop::collection::vec(line, 0..10).prop_map(|lines| lines.join("\n"))
}

proptest! {
    #[test]
    fn expanding_any_pattern_yields_a_glob(pattern in "(?s).{0,32}") {
        prop_assert!(!expand_pattern(&pattern).is_empty());
    }

    #[test]
    fn compiling_any_pattern_list_returns_a_set_or_an_error(patterns in prop::collection::vec("(?s).{0,24}", 0..6)) {
        let _ = compile_patterns(patterns.iter().map(String::as_str));
        let _ = compile_rules(patterns.iter().map(String::as_str));
    }

    #[test]
    fn a_bare_name_matches_a_segment_at_any_depth_and_nothing_longer(name in "[a-z]{1,8}") {
        let set = compile_patterns([name.as_str()]).expect("a bare name compiles");
        for path in [name.clone(), format!("a/{name}"), format!("{name}/b"), format!("a/{name}/b/c")] {
            prop_assert!(set.is_match(&path), "{name:?} does not match {path:?}");
        }
        for path in [format!("{name}z"), format!("z{name}"), format!("0/{name}z/0"), format!("0/z{name}/0")] {
            prop_assert!(!set.is_match(&path), "{name:?} matches {path:?}");
        }
    }

    #[test]
    fn the_last_matching_rule_decides(name in "[a-z]{1,8}") {
        let negated = format!("!{name}");
        let hide_then_show = compile_rules([name.as_str(), negated.as_str()]).expect("compiles");
        prop_assert!(!hide_then_show.is_match(&name));
        let show_then_hide = compile_rules([negated.as_str(), name.as_str()]).expect("compiles");
        prop_assert!(show_then_hide.is_match(&name));
    }

    #[test]
    fn parsing_any_text_as_a_config_returns_a_config_or_an_error(text in "(?s).{0,300}") {
        let _ = crate::config::parse_str(&text);
    }

    #[test]
    fn parsing_text_shaped_like_a_config_returns_a_config_or_an_error(text in document()) {
        if let Ok(config) = crate::config::parse_str(&text) {
            prop_assert_eq!(validate(&config), Ok(()));
            prop_assert_eq!(scan_inputs_digest(&config), scan_inputs_digest(&config));
        }
    }
}

#[test]
fn every_digest_is_sixteen_hex_digits_and_the_same_on_a_second_call() {
    let config = ConfigV1::with_defaults();
    let digests = [
        scan_inputs_digest(&config),
        read_stack_digest(&config),
        embed_policy_digest(&config),
        code_digest(&config.code_search),
        doc_digest(&config.documents, &config.resources),
    ];
    for digest in &digests {
        assert_eq!(digest.len(), DIGEST_LEN, "{digest}");
        assert!(
            digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{digest}"
        );
    }
    assert_eq!(digests[0], scan_inputs_digest(&config));
    assert_eq!(digests[3], code_digest(&config.code_search));
}

#[test]
fn a_chunking_knob_moves_the_code_digest_and_a_scan_input_moves_the_scan_digest() {
    let config = ConfigV1::with_defaults();
    let mut moved = config.clone();
    moved.code_search.max_characters = moved.code_search.max_characters.wrapping_add(1);
    assert_ne!(code_digest(&config.code_search), code_digest(&moved.code_search));
    assert_ne!(scan_inputs_digest(&config), scan_inputs_digest(&moved));
    assert_eq!(
        embed_policy_digest(&config),
        embed_policy_digest(&moved),
        "chunk size is not an embed-policy input"
    );
}
