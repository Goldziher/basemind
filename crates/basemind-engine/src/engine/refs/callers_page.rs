//! The answer of `code_refs` callers for a pinned definition: every name match is collected and
//! graded first, then filtered, ranked and cut into pages by offset, so a page is a prefix of a
//! longer one, the `resolution` filter never leaves a page empty, and `total` is the same on every
//! page.

use super::calls_scan::{BudgetedCallPage, CallScanPage};
use super::resolution::{FinishedPage, finish_page};
use crate::engine::cursor::Cursor;
use crate::engine::error::EngineError;
use crate::engine::types::refs::{ReferenceHit, Resolution, ResolutionCounts, ResolutionFilter};

/// The most name matches one pinned-callers call collects and grades. A name with more matches is
/// answered from the first of them and says so (`truncated`).
pub(crate) const COLLECT_MAX: usize = 10_000;

/// Bytes of the offset a pinned-callers cursor carries.
const OFFSET_LEN: usize = std::mem::size_of::<u64>();

/// A call site's family of languages: sites in one language cannot call a definition in a language
/// of another family. JavaScript, TypeScript and TSX share one; so do C, C++ and Objective-C, and
/// Java, Kotlin and Scala; every other language is its own.
pub(crate) fn language_family(language: &str) -> &str {
    match language {
        "javascript" | "typescript" | "tsx" => "javascript",
        "c" | "cpp" | "objc" => "c",
        "java" | "kotlin" | "scala" => "java",
        other => other,
    }
}

/// How early a grade lists: what was proven first, then the guesses, then what was disproved.
fn rank(resolution: Resolution) -> u8 {
    match resolution {
        Resolution::SameFile => 0,
        Resolution::Imported => 1,
        Resolution::PathMatch => 2,
        Resolution::NameUnique => 3,
        Resolution::ScopeResolved => 4,
        Resolution::NameOnly => 5,
        Resolution::Elsewhere => 6,
        Resolution::External => 7,
    }
}

/// The row offset a pinned-callers cursor resumes at; the stale-cursor error for one that does not
/// carry an offset.
pub(crate) fn offset_of(key: &[u8]) -> Result<usize, EngineError> {
    <[u8; OFFSET_LEN]>::try_from(key)
        .ok()
        .and_then(|bytes| usize::try_from(u64::from_be_bytes(bytes)).ok())
        .ok_or_else(|| crate::engine::cursor::stale_cursor("code_refs"))
}

/// The cursor of the page that starts at row `offset`, before it is stamped with a generation.
fn cursor_at(offset: usize) -> Cursor {
    Cursor::encode_fjall(&(offset as u64).to_be_bytes())
}

#[cfg(test)]
#[path = "callers_page_tests.rs"]
mod tests;

/// One page of pinned callers.
pub(crate) struct RankedCallers {
    /// The page's rows, grouped by file.
    pub(crate) page: BudgetedCallPage,
    /// The unstamped cursor of the next page, when rows remain.
    pub(crate) next: Option<Cursor>,
    /// The rows the filter admits, on every page.
    pub(crate) total: u32,
    pub(crate) default: Option<Resolution>,
    pub(crate) counts: Option<ResolutionCounts>,
}

/// Filter the graded `collected` rows by `filter`, rank them (proven grades first, then path and
/// line), and answer the `limit` rows from `offset`, budgeted to `max_tokens`. `total` is the rows
/// the filter admits, or the name scan's own count when there is no filter, so that rows past the
/// collection still count. The counts cover every collected row before the filter.
pub(crate) fn rank_and_page(
    collected: CallScanPage,
    filter: Option<ResolutionFilter>,
    offset: usize,
    limit: usize,
    name: &str,
    max_tokens: Option<u32>,
) -> RankedCallers {
    let scanned_total = collected.total;
    let mut counts = ResolutionCounts::new();
    for hit in &collected.hits {
        *counts.entry(hit.resolution).or_default() += 1;
    }
    let mut rows: Vec<ReferenceHit> = collected.hits;
    if let Some(filter) = filter {
        rows.retain(|hit| filter.admits(hit.resolution));
    }
    rows.sort_by(|a, b| {
        rank(a.resolution)
            .cmp(&rank(b.resolution))
            .then_with(|| a.path.cmp(&b.path))
            .then(a.line.cmp(&b.line))
            .then(a.column.cmp(&b.column))
    });
    let admitted = rows.len();
    let total = if filter.is_some() {
        u32::try_from(admitted).unwrap_or(u32::MAX)
    } else {
        scanned_total
    };
    let window: Vec<ReferenceHit> = rows.into_iter().skip(offset).take(limit).collect();
    let window_len = window.len();
    let FinishedPage { mut page, default, .. } = finish_page(
        CallScanPage {
            total: scanned_total,
            total_is_partial: false,
            hits: window,
            next_cursor: None,
            stopped_after: None,
            hit_keys: vec![Vec::new(); window_len],
            hit_starts: vec![0; window_len],
        },
        None,
        name,
        max_tokens,
    );
    let answered_to = offset + page.hits.len();
    page.next_cursor = None;
    let says_nothing_more = counts.len() == 1 && counts.keys().next() == default.as_ref();
    RankedCallers {
        next: (answered_to < admitted).then(|| cursor_at(answered_to)),
        page,
        total,
        default,
        counts: (!counts.is_empty() && !says_nothing_more).then_some(counts),
    }
}
