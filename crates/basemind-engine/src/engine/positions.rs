//! Columns in the unit an answer was asked for.
//!
//! Every position the index records counts UTF-8 bytes within its line, which indexes the source
//! and is what `git grep` and tree-sitter report. The Language Server Protocol counts UTF-16 code
//! units instead, so a column after a non-ASCII character differs between the two: `é` is one
//! column in UTF-16 and two in UTF-8, an emoji two and four.

/// The 0-based UTF-16 column of `column` (0-based bytes) on `row` (0-based) of `source`. Bytes that
/// are not valid UTF-8 count one unit each, as the lossy decode the extractor read them through does.
pub(crate) fn utf16_column(source: &[u8], row: u32, column: u32) -> u32 {
    let line = line_bytes(source, row);
    let column = (column as usize).min(line.len());
    let prefix = &line[..column];
    match std::str::from_utf8(prefix) {
        Ok(text) => text.chars().map(char::len_utf16).sum::<usize>() as u32,
        Err(error) => {
            let valid = &prefix[..error.valid_up_to()];
            let units = std::str::from_utf8(valid)
                .map(|text| text.chars().map(char::len_utf16).sum::<usize>())
                .unwrap_or(0);
            (units + (column - error.valid_up_to())) as u32
        }
    }
}

/// The bytes of `row` (0-based), without its terminator.
fn line_bytes(source: &[u8], row: u32) -> &[u8] {
    let start = if row == 0 {
        0
    } else {
        memchr::memchr_iter(b'\n', source)
            .nth(row as usize - 1)
            .map_or(source.len(), |at| at + 1)
    };
    let end = memchr::memchr(b'\n', &source[start..]).map_or(source.len(), |at| start + at);
    &source[start..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ascii_column_is_itself_in_both_units() {
        let source = b"let name = 1;\n";
        assert_eq!(utf16_column(source, 0, 4), 4);
        assert_eq!(utf16_column(source, 0, 11), 11);
    }

    #[test]
    fn a_multibyte_character_counts_its_utf16_units() {
        // `const café = 1;` — `é` is 2 bytes in UTF-8, 1 code unit in UTF-16.
        let source = "const café = 1;\n".as_bytes();
        assert_eq!(utf16_column(source, 0, 11), 10);
        assert_eq!(utf16_column(source, 0, 9), 9);
        assert_eq!(
            utf16_column(source, 0, 10),
            10,
            "a column inside a character counts its bytes one unit each"
        );
    }

    #[test]
    fn a_character_outside_the_basic_plane_counts_two_units() {
        // `let e = "😀"; x` — the emoji is 4 bytes, 2 UTF-16 code units.
        let source = "let s = \"😀\"; x\n".as_bytes();
        let emoji_end = source.iter().position(|&b| b == b';').unwrap() as u32;
        assert_eq!(utf16_column(source, 0, emoji_end), emoji_end - 2);
    }

    #[test]
    fn a_column_past_the_line_end_clamps_to_it() {
        let source = b"ab\ncd\n";
        assert_eq!(utf16_column(source, 0, 99), 2);
        assert_eq!(utf16_column(source, 1, 1), 1);
    }
}
