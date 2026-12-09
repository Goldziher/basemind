//! Property tests for the offset, line and column conversions: every conversion is total on valid
//! input and a position survives a round trip through its UTF-16 column.

use lsp_positions::{Offset, PositionedSubstring, SpanCalculator};
use proptest::prelude::*;
use unicode_segmentation::UnicodeSegmentation;

const PIECES: &[&str] = &[
    "a",
    "Z",
    "0",
    " ",
    "\t",
    "\n",
    "\r",
    "\r\n",
    "\u{e9}",
    "e\u{301}",
    "\u{301}",
    "\u{600}",
    "\u{200d}",
    "\u{4e2d}\u{6587}",
    "\u{1f600}",
    "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
    "\u{1f1e9}\u{1f1ea}",
    "fn main() {}",
];

fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => proptest::collection::vec(proptest::sample::select(PIECES), 0..40).prop_map(|pieces| pieces.concat()),
        1 => any::<String>(),
    ]
}

fn expected_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
}

fn boundaries(line: &str) -> Vec<usize> {
    line.char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(line.len()))
        .collect()
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

proptest! {
    #[test]
    fn lines_match_a_split_on_newline(text in text()) {
        let lines: Vec<PositionedSubstring> = PositionedSubstring::lines_iter(&text).collect();
        let contents: Vec<&str> = lines.iter().map(|line| line.content).collect();
        prop_assert_eq!(contents, expected_lines(&text));
        for line in &lines {
            prop_assert_eq!(line.content, &text[line.utf8_bounds.clone()]);
            prop_assert_eq!(line.utf16_length, utf16_len(line.content));
            prop_assert_eq!(line.grapheme_length, line.content.graphemes(true).count());
        }
    }

    #[test]
    fn every_char_offset_is_listed_once_in_order(text in text()) {
        for line in PositionedSubstring::lines_iter(&text) {
            let offsets: Vec<Offset> = Offset::all_chars(line.content).collect();
            prop_assert_eq!(offsets.len(), line.content.chars().count() + 1);
            let utf8: Vec<usize> = offsets.iter().map(|offset| offset.utf8_offset).collect();
            prop_assert_eq!(utf8, boundaries(line.content));
            prop_assert!(offsets.windows(2).all(|pair| pair[0].utf16_offset < pair[1].utf16_offset));
            prop_assert!(offsets.windows(2).all(|pair| pair[0].grapheme_offset <= pair[1].grapheme_offset));
            let last = offsets[offsets.len() - 1];
            prop_assert_eq!(last.utf8_offset, line.content.len());
            prop_assert_eq!(last.utf16_offset, line.utf16_length);
        }
    }

    #[test]
    fn a_position_survives_a_round_trip_through_its_utf16_column(text in text()) {
        let mut calculator = SpanCalculator::new(&text);
        for (index, line) in PositionedSubstring::lines_iter(&text).enumerate() {
            let start = line.utf8_bounds.start;
            for column in boundaries(line.content) {
                let position = calculator.for_line_and_column(index, start, column);
                prop_assert_eq!(position.line, index);
                prop_assert_eq!(position.column.utf8_offset, column);
                prop_assert_eq!(position.column.utf16_offset, utf16_len(&line.content[..column]));
                prop_assert_eq!(&position.containing_line, &line.utf8_bounds);
                prop_assert!(position.containing_line.start <= position.trimmed_line.start);
                prop_assert!(position.trimmed_line.end <= position.containing_line.end);

                let back = boundaries(line.content)
                    .into_iter()
                    .find(|candidate| utf16_len(&line.content[..*candidate]) == position.column.utf16_offset);
                prop_assert_eq!(back, Some(column));
                let again = calculator.for_line_and_column(index, start, back.unwrap_or(0));
                prop_assert_eq!(again, position);
            }
        }
    }

    #[test]
    fn every_grapheme_index_of_a_line_has_a_position_on_a_char_boundary(text in text()) {
        let mut calculator = SpanCalculator::new(&text);
        for (index, line) in PositionedSubstring::lines_iter(&text).enumerate() {
            let start = line.utf8_bounds.start;
            for grapheme in 0..=line.grapheme_length {
                let position = calculator.for_line_and_grapheme(index, start, grapheme);
                prop_assert!(line.content.is_char_boundary(position.column.utf8_offset));
            }
            prop_assert_eq!(calculator.for_line_and_grapheme(index, start, 0).column.utf8_offset, 0);
        }
    }

    #[test]
    fn a_substring_of_any_boundary_range_is_consistent(
        text in text(),
        first in any::<usize>(),
        second in any::<usize>(),
    ) {
        let first = floor_boundary(&text, first % (text.len() + 1));
        let second = floor_boundary(&text, second % (text.len() + 1));
        let range = first.min(second)..first.max(second);
        let mut substring = PositionedSubstring::from_range(&text, range.clone());
        prop_assert_eq!(substring.content, &text[range.clone()]);
        prop_assert_eq!(substring.utf16_length, utf16_len(&text[range.clone()]));

        substring.trim_whitespace();
        let trimmed = text[range].trim_matches(|c: char| c.is_ascii_whitespace());
        prop_assert_eq!(substring.content, trimmed);
        prop_assert_eq!(&text[substring.utf8_bounds.clone()], trimmed);
        prop_assert_eq!(substring.utf16_length, utf16_len(trimmed));
    }

    #[test]
    fn a_line_from_any_char_boundary_ends_at_the_next_newline(text in text(), at in any::<usize>()) {
        let at = floor_boundary(&text, at % (text.len() + 1));
        let line = PositionedSubstring::from_line(&text, at);
        let rest = &text[at..];
        prop_assert_eq!(line.content, rest.split('\n').next().unwrap_or(""));
        prop_assert_eq!(line.utf8_bounds, at..at + line.content.len());
    }
}

#[test]
fn an_empty_file_has_no_lines() {
    assert_eq!(PositionedSubstring::lines_iter("").count(), 0);
}

#[test]
fn a_file_without_a_trailing_newline_keeps_its_last_line() {
    let lines: Vec<&str> = PositionedSubstring::lines_iter("a\nb")
        .map(|line| line.content)
        .collect();
    assert_eq!(lines, ["a", "b"]);
}

#[test]
fn a_crlf_line_keeps_its_carriage_return_and_a_lone_cr_does_not_split() {
    let lines: Vec<&str> = PositionedSubstring::lines_iter("a\r\nb\rc")
        .map(|line| line.content)
        .collect();
    assert_eq!(lines, ["a\r", "b\rc"]);
}

#[test]
fn a_combining_mark_belongs_to_the_grapheme_it_extends() {
    let indexes: Vec<usize> = Offset::all_chars("e\u{301}x")
        .map(|offset| offset.grapheme_offset)
        .collect();
    assert_eq!(indexes, [0, 0, 1, 2]);
    let end = Offset::all_chars("e\u{301}")
        .last()
        .map(|offset| offset.grapheme_offset);
    assert_eq!(end, Some(Offset::string_length("e\u{301}").grapheme_offset));
}

#[test]
fn trimming_whitespace_before_a_combining_mark_counts_graphemes_of_the_remainder() {
    let mut line = PositionedSubstring::from_line(" \u{301}x", 0);
    line.trim_whitespace();
    assert_eq!(
        line.grapheme_length,
        Offset::string_length(line.content).grapheme_offset
    );
}

#[test]
fn a_column_inside_a_character_resolves_to_the_start_of_that_character() {
    let text = "a\u{e9}b";
    let mut calculator = SpanCalculator::new(text);
    let column = calculator.for_line_and_column(0, 0, 2).column;
    assert_eq!((column.utf8_offset, column.utf16_offset), (1, 1));
}

#[test]
fn a_column_past_the_end_of_the_line_resolves_to_the_end_of_the_line() {
    let text = "a\u{e9}b";
    let mut calculator = SpanCalculator::new(text);
    let column = calculator.for_line_and_column(0, 0, 99).column;
    assert_eq!(
        (column.utf8_offset, column.utf16_offset, column.grapheme_offset),
        (4, 3, 3)
    );
}

#[test]
fn a_grapheme_past_the_end_of_the_line_resolves_to_the_end_of_the_line() {
    let text = "e\u{301}x";
    let mut calculator = SpanCalculator::new(text);
    let column = calculator.for_line_and_grapheme(0, 0, 99).column;
    assert_eq!((column.utf8_offset, column.grapheme_offset), (4, 2));
}

#[test]
fn a_grapheme_after_a_multi_code_point_cluster_starts_after_the_whole_cluster() {
    let text = "e\u{301}x";
    let mut calculator = SpanCalculator::new(text);
    let column = calculator.for_line_and_grapheme(0, 0, 1).column;
    assert_eq!(column.utf8_offset, 3);
}
