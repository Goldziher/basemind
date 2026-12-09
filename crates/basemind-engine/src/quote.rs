//! How a caller-supplied value appears in an answer.
//!
//! A refusal that quotes the offending value in full costs the caller as much as the argument: a
//! pasted log or a minified file passed by mistake came back as a one-to-three-megabyte error,
//! which no `max_tokens` bounds (#893). [`excerpt`] keeps the first [`EXCERPT_CHARS`] characters and
//! appends the real length, so the caller sees what it sent without paying for all of it.

/// Characters kept from the front of a caller-supplied value.
pub const EXCERPT_CHARS: usize = 120;

/// `text` as a bounded quote: unchanged up to [`EXCERPT_CHARS`], else its head, an ellipsis and the
/// real character count.
pub fn excerpt(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(EXCERPT_CHARS).collect();
    if chars.next().is_none() {
        return head;
    }
    format!("{head}… ({} chars)", text.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_value_is_unchanged() {
        assert_eq!(excerpt("src/lib.rs"), "src/lib.rs");
        assert_eq!(excerpt(&"x".repeat(EXCERPT_CHARS)), "x".repeat(EXCERPT_CHARS));
    }

    #[test]
    fn a_long_value_is_cut_to_its_head_and_its_length() {
        let long = "x".repeat(100_000);
        let quote = excerpt(&long);
        assert!(quote.ends_with("(100000 chars)"), "{quote}");
        assert_eq!(quote.chars().filter(|c| *c == 'x').count(), EXCERPT_CHARS);
    }

    #[test]
    fn a_multibyte_value_is_cut_on_a_character_boundary() {
        let long = "é".repeat(1000);
        let quote = excerpt(&long);
        assert!(quote.starts_with(&"é".repeat(EXCERPT_CHARS)), "{quote}");
        assert!(quote.ends_with("(1000 chars)"), "{quote}");
    }
}
