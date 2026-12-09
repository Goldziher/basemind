//! Properties of what a `code_grep` hit shows of its line: the clip is bounded, keeps the match
//! whenever it fits, and never splits a character; a line is read back without its terminator.

use proptest::prelude::*;

use super::*;

/// Text of mixed widths: ASCII, two-, three- and four-byte characters.
fn wide_text(max_chars: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![Just('a'), Just('é'), Just('語'), Just('🦀'), any::<char>()],
        0..max_chars,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

proptest! {
    #[test]
    fn a_clipped_line_is_bounded_and_keeps_a_match_that_fits(
        line in wide_text(900),
        from in any::<prop::sample::Index>(),
        width in 0usize..=100,
    ) {
        // At most 100 characters of at most 4 bytes: a match that fits the window.
        let bounds: Vec<usize> = line.char_indices().map(|(at, _)| at).chain([line.len()]).collect();
        let first = from.index(bounds.len());
        let (start, end) = (bounds[first], bounds[(first + width).min(bounds.len() - 1)]);

        let clipped = clip_line(&line, start, end - start);

        prop_assert!(clipped.len() <= LINE_TEXT_MAX + 2 * '…'.len_utf8(), "{} bytes", clipped.len());
        if line.len() <= LINE_TEXT_MAX {
            prop_assert_eq!(&clipped, &line);
        } else {
            prop_assert!(clipped.contains(&line[start..end]), "the match {:?} is not in {clipped:?}", &line[start..end]);
        }
    }

    #[test]
    fn a_context_line_keeps_its_head(line in wide_text(900)) {
        let clipped = clip_line(&line, 0, 0);
        prop_assert!(clipped.len() <= LINE_TEXT_MAX + 2 * '…'.len_utf8());
        let head = clipped.trim_end_matches('…');
        prop_assert!(line.starts_with(head));
    }

    #[test]
    fn a_line_is_read_without_its_terminator(source in "[a-z\r\n]{0,80}") {
        let mut starts = vec![0];
        starts.extend(source.match_indices('\n').map(|(at, _)| at + 1));
        for (index, expected) in source.split('\n').enumerate() {
            prop_assert_eq!(line_text(&source, &starts, index), expected.trim_end_matches('\r'));
        }
    }
}
