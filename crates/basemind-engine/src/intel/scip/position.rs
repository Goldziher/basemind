//! SCIP positions to byte offsets in a source file.
//!
//! A SCIP range is a line and a character count in the document's code units (UTF-8 bytes, UTF-16
//! units or UTF-32 scalars). The ingest keys edges by byte offset, so each range converts against the
//! file's current bytes. A conversion that cannot land on a character boundary inside the file is
//! `None`, which the caller treats as the document being stale.
//!
//! Lines split on `\n` only, as SCIP indexers count them. An all-ASCII line converts in constant
//! time whatever the encoding; only a line with non-ASCII text is walked.

use super::proto::{PositionEncoding, Range};

/// The line starts of one file, and which lines hold non-ASCII bytes.
pub struct LineIndex {
    starts: Vec<u32>,
    non_ascii: Vec<bool>,
    len: u32,
}

impl LineIndex {
    /// Index `text`. `None` when the file is larger than a `u32` offset can address.
    pub fn new(text: &[u8]) -> Option<Self> {
        let len = u32::try_from(text.len()).ok()?;
        let mut starts = vec![0u32];
        let mut non_ascii = vec![false];
        for (at, byte) in text.iter().enumerate() {
            if *byte == b'\n' {
                starts.push(u32::try_from(at + 1).ok()?);
                non_ascii.push(false);
            } else if !byte.is_ascii()
                && let Some(last) = non_ascii.last_mut()
            {
                *last = true;
            }
        }
        Some(Self { starts, non_ascii, len })
    }

    fn line_bounds(&self, line: u32) -> Option<(u32, u32)> {
        let index = usize::try_from(line).ok()?;
        let start = *self.starts.get(index)?;
        let end = self.starts.get(index + 1).map_or(self.len, |next| *next);
        Some((start, end))
    }

    /// The byte offset of `character` code units into `line`. A position at the very end of the line
    /// (before its newline) is valid.
    pub fn byte_offset(&self, text: &[u8], line: u32, character: u32, encoding: PositionEncoding) -> Option<u32> {
        let (start, end) = self.line_bounds(line)?;
        let line_bytes = text.get(start as usize..end as usize)?;
        let content_len = u32::try_from(line_bytes.strip_suffix(b"\n").map_or(line_bytes.len(), <[u8]>::len)).ok()?;
        let ascii = !self.non_ascii.get(usize::try_from(line).ok()?).copied()?;
        if ascii || matches!(encoding, PositionEncoding::Utf8 | PositionEncoding::Unspecified) {
            return (character <= content_len).then(|| start + character);
        }
        let content = std::str::from_utf8(line_bytes.get(..content_len as usize)?).ok()?;
        let mut units = 0u32;
        for (offset, ch) in content.char_indices() {
            if units == character {
                return u32::try_from(offset).ok().map(|offset| start + offset);
            }
            if units > character {
                return None;
            }
            units += match encoding {
                PositionEncoding::Utf16 => u32::try_from(ch.len_utf16()).ok()?,
                _ => 1,
            };
        }
        (units == character).then(|| start + content_len)
    }

    /// The byte span of `range`, with `start <= end`.
    pub fn byte_span(&self, text: &[u8], range: Range, encoding: PositionEncoding) -> Option<(u32, u32)> {
        let start = self.byte_offset(text, range.start_line, range.start_character, encoding)?;
        let end = self.byte_offset(text, range.end_line, range.end_character, encoding)?;
        (start <= end).then_some((start, end))
    }
}

#[cfg(test)]
#[path = "position_tests.rs"]
mod tests;
