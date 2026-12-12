//! Whether a SCIP document still describes the file on disk (issue #810).
//!
//! An index is a snapshot. A document is fresh when the file's current content matches what the
//! indexer saw:
//!
//! - When the document carries its `text`, the file's bytes must equal it. That settles it.
//! - Otherwise the file must not be newer than the index, and a sample of the document's definitions
//!   must each sit on the name their symbol ends in (the text at the range equals the last
//!   descriptor). A definition whose range no longer lands in the file, or on that name, makes the
//!   document stale.
//!
//! A document without `text` is checked further per occurrence by [`use_matches`], which the ingest
//! applies to every reference it would turn into an edge.

use std::time::SystemTime;

use super::family;
use super::position::LineIndex;
use super::proto::{Document, Occurrence};
use super::symbol::{self, DescriptorKind};

/// The most definitions of one document the freshness sample verifies.
pub const SAMPLE_SIZE: usize = 32;

/// Why a document is not fresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StaleReason {
    /// The file no longer exists or cannot be read.
    SourceMissing,
    /// The document's recorded text differs from the file.
    TextDiffers,
    /// The file was modified after the index was written.
    SourceNewerThanIndex,
    /// A sampled definition no longer sits on its symbol's name.
    SampleMismatch,
}

impl StaleReason {
    /// The snake_case name used in answers and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SourceMissing => "source_missing",
            Self::TextDiffers => "text_differs",
            Self::SourceNewerThanIndex => "source_newer_than_index",
            Self::SampleMismatch => "sample_mismatch",
        }
    }
}

/// How a fresh document was established as fresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// Its recorded text equals the file: every position in it is exact.
    Text,
    /// Mtime and the definition sample agree: individual uses still need [`use_matches`].
    Sampled,
}

/// What a sampled occurrence showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The text at the range is the symbol's name.
    Match,
    /// The range is out of the file or the text is not the name.
    Mismatch,
    /// The symbol has no name to compare (a local, a namespace, a constructor).
    Unverifiable,
}

/// The name the text of `occurrence` should spell, when it can be checked: not for a local, a
/// namespace, a constructor or a macro, nor for a name its indexer leaves unspelled
/// ([`family::leaves_unspelled`]).
fn spelled_name(document: &Document<'_>, occurrence: &Occurrence<'_>) -> Option<String> {
    let (name, kind) = symbol::last_descriptor(occurrence.symbol)?;
    let checkable = kind.is_spelled_in_source() && !name.starts_with('<') && kind != DescriptorKind::Macro;
    (checkable && !family::leaves_unspelled(occurrence.symbol, document.language, &name, occurrence.is_definition()))
        .then_some(name)
}

fn verdict(document: &Document<'_>, source: &[u8], lines: &LineIndex, occurrence: &Occurrence<'_>) -> Verdict {
    let Some((start, end)) = lines.byte_span(source, occurrence.range, document.position_encoding) else {
        return Verdict::Mismatch;
    };
    let Some(name) = spelled_name(document, occurrence) else {
        return Verdict::Unverifiable;
    };
    match source.get(start as usize..end as usize) {
        Some(text) if text == name.as_bytes() => Verdict::Match,
        _ => Verdict::Mismatch,
    }
}

/// Whether `occurrence`, a reference in a document verified only by sampling, still sits on the name
/// its symbol ends in. A reference whose symbol has no checkable name passes when its range lands in
/// the file.
pub fn use_matches(document: &Document<'_>, source: &[u8], lines: &LineIndex, occurrence: &Occurrence<'_>) -> bool {
    verdict(document, source, lines, occurrence) != Verdict::Mismatch
}

/// Check `document` against the file's `source` bytes.
///
/// `source_modified` and `index_modified` are the file's and the index's mtimes; when either is
/// unknown the mtime comparison is skipped and the sample decides.
pub fn check(
    document: &Document<'_>,
    source: &[u8],
    lines: &LineIndex,
    source_modified: Option<SystemTime>,
    index_modified: Option<SystemTime>,
) -> Result<Basis, StaleReason> {
    if let Some(text) = document.text {
        return if text == source {
            Ok(Basis::Text)
        } else {
            Err(StaleReason::TextDiffers)
        };
    }
    if let (Some(source_modified), Some(index_modified)) = (source_modified, index_modified)
        && source_modified > index_modified
    {
        return Err(StaleReason::SourceNewerThanIndex);
    }
    let definitions: Vec<&Occurrence<'_>> = document
        .occurrences
        .iter()
        .filter(|occurrence| occurrence.is_definition())
        .collect();
    let step = definitions.len().div_ceil(SAMPLE_SIZE).max(1);
    let mismatch = definitions
        .iter()
        .step_by(step)
        .any(|occurrence| verdict(document, source, lines, occurrence) == Verdict::Mismatch);
    if mismatch {
        return Err(StaleReason::SampleMismatch);
    }
    Ok(Basis::Sampled)
}

#[cfg(test)]
#[path = "fresh_tests.rs"]
mod tests;
