//! Properties of the answer-text decoder over text it was not given by the encoder.

use proptest::prelude::*;

use super::*;

/// Lines in the shapes the decoder reads: TOON headers and rows, file and symbol headers, numbered
/// rows, quoted names and the odd stray byte.
fn line() -> impl Strategy<Value = String> {
    prop_oneof![
        "(?s).{0,24}",
        "# [a-z/._-]{0,16}",
        "## [a-zA-Z_ ]{0,12}",
        Just("##".to_string()),
        "[0-9]{1,4}: [a-z(){} ]{0,16}",
        "[a-z]{1,8}\\[[0-9]{1,2}\\]\\{[a-z,]{0,12}\\}:",
        "\"[a-z\\\\\"]{0,8}\"",
        "[a-z]{1,8}: [a-z0-9\"]{0,8}",
    ]
}

fn document() -> impl Strategy<Value = String> {
    prop::collection::vec(line(), 0..12).prop_map(|lines| lines.join("\n"))
}

proptest! {
    #[test]
    fn decoding_any_text_returns_a_value_or_an_error(text in "(?s).{0,200}") {
        let _ = decode(&text);
    }

    #[test]
    fn decoding_text_shaped_like_an_answer_returns_a_value_or_an_error(text in document()) {
        let _ = decode(&text);
    }

    #[test]
    fn decoding_text_cut_at_any_character_returns_a_value_or_an_error(text in document()) {
        for (at, _) in text.char_indices() {
            let _ = decode(&text[..at]);
        }
    }
}
