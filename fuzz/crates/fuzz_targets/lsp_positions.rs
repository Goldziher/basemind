//! Offset, line and column conversions over arbitrary UTF-8 with an arbitrary choice of lines,
//! columns and byte ranges: every conversion on a valid input is total and consistent.

#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use lsp_positions::{Offset, PositionedSubstring, SpanCalculator};

const MAX_TEXT_BYTES: usize = 4096;
const MAX_PICKS: usize = 64;

#[derive(Arbitrary, Debug)]
struct Input {
    text: String,
    picks: Vec<(u16, u16)>,
    range: (u16, u16),
}

/// The greatest char boundary of `text` that is at most `index`.
fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fuzz_target!(|input: Input| {
    let text = &input.text[..floor_boundary(&input.text, MAX_TEXT_BYTES)];

    let lines: Vec<PositionedSubstring> = PositionedSubstring::lines_iter(text).collect();
    for line in &lines {
        assert_eq!(line.content, &text[line.utf8_bounds.clone()]);
        assert_eq!(line.utf16_length, line.content.encode_utf16().count());
        let length = Offset::string_length(line.content);
        assert_eq!(length.utf8_offset, line.content.len());
        assert_eq!(length.utf16_offset, line.utf16_length);
        let columns: Vec<Offset> = Offset::all_chars(line.content).collect();
        assert_eq!(columns.len(), line.content.chars().count() + 1);
        assert!(columns.windows(2).all(|pair| pair[0].utf8_offset < pair[1].utf8_offset));
        assert_eq!(columns.last().map(|last| last.utf8_offset), Some(line.content.len()));
        assert_eq!(columns.last().map(|last| last.utf16_offset), Some(line.utf16_length));
        let mut trimmed = line.clone();
        trimmed.trim_whitespace();
        assert!(line.utf8_bounds.start <= trimmed.utf8_bounds.start);
        assert!(trimmed.utf8_bounds.end <= line.utf8_bounds.end);
    }

    let mut calculator = SpanCalculator::new(text);
    if !lines.is_empty() {
        for &(line_pick, column_pick) in input.picks.iter().take(MAX_PICKS) {
            let index = usize::from(line_pick) % lines.len();
            let line = &lines[index];
            let start = line.utf8_bounds.start;

            let column = floor_boundary(line.content, usize::from(column_pick));
            let position = calculator.for_line_and_column(index, start, column);
            assert_eq!(position.line, index);
            assert_eq!(position.column.utf8_offset, column);
            assert_eq!(
                position.column.utf16_offset,
                line.content[..column].encode_utf16().count()
            );
            assert_eq!(position.containing_line, line.utf8_bounds);
            assert!(position.containing_line.start <= position.trimmed_line.start);
            assert!(position.trimmed_line.end <= position.containing_line.end);

            let grapheme = usize::from(column_pick) % (line.grapheme_length + 1);
            let position = calculator.for_line_and_grapheme(index, start, grapheme);
            assert!(line.content.is_char_boundary(position.column.utf8_offset));
        }
    }

    let first = floor_boundary(text, usize::from(input.range.0));
    let second = floor_boundary(text, usize::from(input.range.1));
    let range = first.min(second)..first.max(second);
    let mut substring = PositionedSubstring::from_range(text, range.clone());
    assert_eq!(substring.content, &text[range]);
    substring.trim_whitespace();
    let line_start = floor_boundary(text, usize::from(input.range.0));
    let _ = PositionedSubstring::from_line(text, line_start);
});
