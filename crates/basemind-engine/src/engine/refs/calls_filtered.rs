//! The unpinned call-site scan under a `resolution` filter: chunks of the name scan are graded and
//! filtered until the page holds `limit` admitted rows, so a filter never leaves a page short of
//! rows that a later scan key would have admitted.

use super::calls_scan::{CallScanPage, scan_calls};
use super::matching::Matching;
use super::resolution::{UseSources, classify_references};
use crate::engine::cursor::Cursor;
use crate::engine::error::EngineError;
use crate::engine::scope::ChangeScope;
use crate::engine::types::refs::{ResolutionCounts, ResolutionFilter};
use crate::index::view::IndexView;

/// Scanned rows per admitted row a filtered page may examine before it settles for a partial page.
const SCAN_ROWS_PER_ADMITTED: usize = 8;

/// Fewest scanned rows a filtered page examines, however small its `limit`.
const SCAN_ROWS_MIN: usize = 2_000;

/// A filtered scan's admitted rows, and the rows per resolution over every row scanned to fill it.
pub(crate) struct AdmittedScan {
    pub(crate) page: CallScanPage,
    pub(crate) counts: ResolutionCounts,
}

/// The name scan of `name` continued from `cursor_after` in chunks of `limit` rows, each graded by
/// [`classify_references`] and filtered by `filter`, until `limit` rows are admitted, the scan ends,
/// or the scanned rows reach the cap. The page's cursor is the last row it answers for (the last
/// admitted row when full, the last scanned key otherwise), so a resumed page skips nothing. Its
/// `total` is the rows admitted, a lower bound while a cursor remains. The generation of the key
/// order is the first chunk's.
#[allow(
    clippy::too_many_arguments,
    reason = "the scan's window, scope and filter, all needed per chunk"
)]
pub(crate) fn scan_admitted(
    idx: &dyn IndexView,
    sources: &mut UseSources<'_>,
    name: &str,
    matching: Matching,
    limit: usize,
    cursor_after: Option<&[u8]>,
    scope: Option<&ChangeScope>,
    filter: ResolutionFilter,
) -> Result<(AdmittedScan, u64), EngineError> {
    let scan_cap = limit.saturating_mul(SCAN_ROWS_PER_ADMITTED).max(SCAN_ROWS_MIN);
    let mut after = cursor_after.map(<[u8]>::to_vec);
    let mut admitted = CallScanPage::finish(0, false, Vec::new(), Vec::new(), Vec::new(), false, None);
    let mut counts = ResolutionCounts::new();
    let mut scanned = 0usize;
    let mut generation = None;
    loop {
        let (mut chunk, chunk_generation) = scan_calls(idx, name, matching, limit, after.as_deref(), scope)?;
        generation.get_or_insert(chunk_generation);
        classify_references(idx, sources, &mut chunk.hits, &chunk.hit_starts);
        scanned += chunk.hits.len();
        let chunk_len = chunk.hits.len();
        let rows = chunk.hits.into_iter().zip(chunk.hit_keys).zip(chunk.hit_starts);
        let mut full_at = None;
        for (at, ((hit, key), start)) in rows.enumerate() {
            *counts.entry(hit.resolution).or_default() += 1;
            if !filter.admits(hit.resolution) {
                continue;
            }
            let last_key = key.clone();
            admitted.hits.push(hit);
            admitted.hit_keys.push(key);
            admitted.hit_starts.push(start);
            if admitted.hits.len() == limit {
                full_at = Some((at, last_key));
                break;
            }
        }
        if let Some((at, key)) = full_at {
            let more = at + 1 < chunk_len || chunk.next_cursor.is_some();
            admitted.next_cursor = more.then(|| Cursor::encode_fjall(&key));
            break;
        }
        admitted.next_cursor = chunk.next_cursor;
        let Some(cursor) = &admitted.next_cursor else {
            break;
        };
        if scanned >= scan_cap {
            break;
        }
        after = Some(cursor.decode_fjall()?);
    }
    admitted.total = u32::try_from(admitted.hits.len()).unwrap_or(u32::MAX);
    admitted.total_is_partial = admitted.next_cursor.is_some();
    let generation = generation.unwrap_or_default();
    Ok((AdmittedScan { page: admitted, counts }, generation))
}
