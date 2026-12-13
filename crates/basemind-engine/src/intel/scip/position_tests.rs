use super::*;

fn span(text: &str, range: (u32, u32, u32), encoding: PositionEncoding) -> Option<(u32, u32)> {
    let index = LineIndex::new(text.as_bytes()).expect("index");
    index.byte_span(
        text.as_bytes(),
        Range {
            start_line: range.0,
            start_character: range.1,
            end_line: range.0,
            end_character: range.2,
        },
        encoding,
    )
}

#[test]
fn ascii_lines_convert_the_same_in_every_encoding() {
    let text = "func a() {}\nfunc bb() {}\n";
    for encoding in [PositionEncoding::Utf8, PositionEncoding::Utf16, PositionEncoding::Utf32] {
        assert_eq!(span(text, (1, 5, 7), encoding), Some((17, 19)), "{encoding:?}");
    }
}

#[test]
fn a_wide_character_counts_two_utf16_units_one_utf32_scalar_and_its_utf8_bytes() {
    // "a😀b": the emoji is 4 UTF-8 bytes, 2 UTF-16 units, 1 scalar; `b` follows it.
    let text = "a😀b\n";
    assert_eq!(span(text, (0, 5, 6), PositionEncoding::Utf8), Some((5, 6)));
    assert_eq!(span(text, (0, 3, 4), PositionEncoding::Utf16), Some((5, 6)));
    assert_eq!(span(text, (0, 2, 3), PositionEncoding::Utf32), Some((5, 6)));
}

#[test]
fn a_position_inside_a_surrogate_pair_is_refused() {
    assert_eq!(span("a😀b\n", (0, 2, 3), PositionEncoding::Utf16), None);
}

#[test]
fn a_position_past_the_line_or_the_file_is_refused() {
    let text = "ab\ncd";
    assert_eq!(span(text, (0, 0, 3), PositionEncoding::Utf8), None);
    assert_eq!(span(text, (5, 0, 1), PositionEncoding::Utf8), None);
    assert_eq!(span(text, (0, 0, 2), PositionEncoding::Utf8), Some((0, 2)));
    assert_eq!(
        span(text, (1, 0, 2), PositionEncoding::Utf8),
        Some((3, 5)),
        "the last line has no newline"
    );
}

#[test]
fn a_reversed_range_is_refused() {
    assert_eq!(span("abcdef\n", (0, 4, 2), PositionEncoding::Utf8), None);
}

#[test]
fn a_range_may_end_on_a_later_line() {
    let text = "ab\ncd\n";
    let index = LineIndex::new(text.as_bytes()).expect("index");
    let range = Range {
        start_line: 0,
        start_character: 1,
        end_line: 1,
        end_character: 1,
    };
    assert_eq!(
        index.byte_span(text.as_bytes(), range, PositionEncoding::Utf8),
        Some((1, 4))
    );
}

#[test]
fn a_non_utf8_line_cannot_convert_in_a_wide_encoding() {
    let bytes = [b'a', 0xff, b'b', b'\n'];
    let index = LineIndex::new(&bytes).expect("index");
    assert_eq!(index.byte_offset(&bytes, 0, 1, PositionEncoding::Utf16), None);
    assert_eq!(index.byte_offset(&bytes, 0, 1, PositionEncoding::Utf8), Some(1));
}
