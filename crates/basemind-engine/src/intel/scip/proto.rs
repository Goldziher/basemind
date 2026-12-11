//! The SCIP messages this reader uses, decoded by hand from `scip.proto`.
//!
//! Only the fields the ingest reads are decoded; every other field is skipped by wire type, so an
//! index written by a newer protocol revision still reads. Field numbers:
//!
//! - `Index`: `metadata = 1`, `documents = 2`, `external_symbols = 3`.
//! - `Metadata`: `tool_info = 2` (`ToolInfo`: `name = 1`, `version = 2`), `project_root = 3`.
//! - `Document`: `relative_path = 1`, `occurrences = 2`, `language = 4`, `text = 5`,
//!   `position_encoding = 6`.
//! - `Occurrence`: `range = 1` (packed `int32`), `symbol = 2`, `symbol_roles = 3`.
//!
//! A document borrows its strings from the buffer it was decoded from, so the reader's memory is one
//! document at a time.

use super::wire::{Cursor, DecodeError, WireType};

pub(super) const INDEX_METADATA: u32 = 1;
pub(super) const INDEX_DOCUMENTS: u32 = 2;

/// `SymbolRole.Definition`.
pub const ROLE_DEFINITION: i32 = 0x1;
/// `SymbolRole.Import`.
pub const ROLE_IMPORT: i32 = 0x2;
/// `SymbolRole.WriteAccess`.
pub const ROLE_WRITE_ACCESS: i32 = 0x4;
/// `SymbolRole.ReadAccess`.
pub const ROLE_READ_ACCESS: i32 = 0x8;

/// The code units a document's character offsets count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionEncoding {
    /// `UnspecifiedPositionEncoding`: read as UTF-8 code units, which is exact for ASCII lines and
    /// is caught by the freshness sample when a non-ASCII line makes it wrong.
    Unspecified,
    Utf8,
    Utf16,
    Utf32,
}

impl PositionEncoding {
    fn from_wire(value: u64) -> Self {
        match value {
            1 => Self::Utf8,
            2 => Self::Utf16,
            3 => Self::Utf32,
            _ => Self::Unspecified,
        }
    }
}

/// The index's `Metadata`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Metadata {
    pub tool_name: String,
    pub tool_version: String,
    /// The `file://` URI the documents' paths are relative to.
    pub project_root: String,
}

/// A source range, as the four numbers of an `Occurrence` (a three-number range repeats its start line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
}

/// One `Occurrence`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Occurrence<'a> {
    pub range: Range,
    pub symbol: &'a str,
    pub roles: i32,
}

impl Occurrence<'_> {
    pub fn is_definition(&self) -> bool {
        self.roles & ROLE_DEFINITION != 0
    }
}

/// One `Document`. An occurrence whose range is malformed is dropped and counted in `malformed_ranges`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document<'a> {
    pub relative_path: &'a str,
    pub language: &'a str,
    pub position_encoding: PositionEncoding,
    /// The source text the indexer saw, when it recorded it.
    pub text: Option<&'a [u8]>,
    pub occurrences: Vec<Occurrence<'a>>,
    pub malformed_ranges: u32,
}

/// Decode a `Metadata` message.
pub(super) fn parse_metadata(buf: &[u8]) -> Result<Metadata, DecodeError> {
    let mut metadata = Metadata::default();
    let mut cursor = Cursor::new(buf);
    while !cursor.at_end() {
        match cursor.field()? {
            (2, WireType::Delimited) => parse_tool_info(cursor.delimited()?, &mut metadata)?,
            (3, WireType::Delimited) => metadata.project_root = cursor.string()?.to_string(),
            (_, wire) => cursor.skip(wire)?,
        }
    }
    Ok(metadata)
}

fn parse_tool_info(buf: &[u8], metadata: &mut Metadata) -> Result<(), DecodeError> {
    let mut cursor = Cursor::new(buf);
    while !cursor.at_end() {
        match cursor.field()? {
            (1, WireType::Delimited) => metadata.tool_name = cursor.string()?.to_string(),
            (2, WireType::Delimited) => metadata.tool_version = cursor.string()?.to_string(),
            (_, wire) => cursor.skip(wire)?,
        }
    }
    Ok(())
}

/// Decode a `Document` message.
pub(super) fn parse_document(buf: &[u8]) -> Result<Document<'_>, DecodeError> {
    let mut document = Document {
        relative_path: "",
        language: "",
        position_encoding: PositionEncoding::Unspecified,
        text: None,
        occurrences: Vec::new(),
        malformed_ranges: 0,
    };
    let mut cursor = Cursor::new(buf);
    while !cursor.at_end() {
        match cursor.field()? {
            (1, WireType::Delimited) => document.relative_path = cursor.string()?,
            (2, WireType::Delimited) => match parse_occurrence(cursor.delimited()?)? {
                Some(occurrence) => document.occurrences.push(occurrence),
                None => document.malformed_ranges += 1,
            },
            (4, WireType::Delimited) => document.language = cursor.string()?,
            (5, WireType::Delimited) => document.text = Some(cursor.delimited()?).filter(|text| !text.is_empty()),
            (6, WireType::Varint) => document.position_encoding = PositionEncoding::from_wire(cursor.varint()?),
            (_, wire) => cursor.skip(wire)?,
        }
    }
    Ok(document)
}

/// Decode an `Occurrence`. `Ok(None)` for one whose range is not three or four non-negative numbers
/// in order.
fn parse_occurrence(buf: &[u8]) -> Result<Option<Occurrence<'_>>, DecodeError> {
    let mut numbers: Vec<i32> = Vec::with_capacity(4);
    let mut symbol = "";
    let mut roles = 0i32;
    let mut cursor = Cursor::new(buf);
    while !cursor.at_end() {
        match cursor.field()? {
            (1, WireType::Delimited) => {
                let mut packed = Cursor::new(cursor.delimited()?);
                while !packed.at_end() {
                    push_number(&mut numbers, packed.varint()?);
                }
            }
            (1, WireType::Varint) => push_number(&mut numbers, cursor.varint()?),
            (2, WireType::Delimited) => symbol = cursor.string()?,
            (3, WireType::Varint) => roles = i32::try_from(cursor.varint()?).unwrap_or(0),
            (_, wire) => cursor.skip(wire)?,
        }
    }
    Ok(range_of(&numbers).map(|range| Occurrence { range, symbol, roles }))
}

/// Keep a range number. A negative or oversized one becomes `-1`; more than five numbers stop being
/// kept, which `range_of` rejects as a range of the wrong length.
fn push_number(numbers: &mut Vec<i32>, value: u64) {
    if numbers.len() < 5 {
        let signed = i64::from_ne_bytes(value.to_ne_bytes());
        numbers.push(i32::try_from(signed).unwrap_or(-1));
    }
}

fn range_of(numbers: &[i32]) -> Option<Range> {
    let unsigned = |value: i32| u32::try_from(value).ok();
    let range = match *numbers {
        [line, start, end] => Range {
            start_line: unsigned(line)?,
            start_character: unsigned(start)?,
            end_line: unsigned(line)?,
            end_character: unsigned(end)?,
        },
        [start_line, start, end_line, end] => Range {
            start_line: unsigned(start_line)?,
            start_character: unsigned(start)?,
            end_line: unsigned(end_line)?,
            end_character: unsigned(end)?,
        },
        _ => return None,
    };
    let ordered = (range.start_line, range.start_character) <= (range.end_line, range.end_character);
    ordered.then_some(range)
}

#[cfg(test)]
#[path = "proto_tests.rs"]
mod tests;
