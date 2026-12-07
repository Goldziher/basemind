//! `rank_and_page` filters and ranks a synthetic collection, so the filter/rank/total contract is
//! covered without resolution facts.

use super::rank_and_page;
use crate::engine::refs::calls_scan::CallScanPage;
use crate::engine::types::refs::{ReferenceHit, Resolution, ResolutionFilter};
use crate::path::RelPath;

fn hit(path: &str, line: u32, resolution: Resolution) -> ReferenceHit {
    ReferenceHit {
        path: RelPath::from(path),
        line,
        column: 0,
        callee: String::new(),
        resolution,
        elide_resolution: false,
        shared_line: false,
        stale: false,
        ambiguous: false,
    }
}

fn collected(hits: Vec<ReferenceHit>) -> CallScanPage {
    let total = u32::try_from(hits.len()).expect("fixture fits");
    let len = hits.len();
    CallScanPage {
        total,
        total_is_partial: false,
        hits,
        next_cursor: None,
        stopped_after: None,
        hit_keys: vec![Vec::new(); len],
        hit_starts: vec![0; len],
    }
}

/// The page is cut rank-first: with one row of room and the proven caller sorting after the
/// name-only ones, the proven caller is the row kept.
#[test]
fn the_window_is_cut_by_rank_not_by_path() {
    let page = rank_and_page(
        collected(vec![
            hit("a.py", 1, Resolution::NameOnly),
            hit("z.py", 2, Resolution::SameFile),
            hit("m.py", 3, Resolution::Imported),
        ]),
        None,
        0,
        1,
        "target",
        None,
    );
    assert_eq!(page.page.hits.len(), 1);
    assert_eq!(page.page.hits[0].resolution, Resolution::SameFile);
    assert_eq!(page.total, 3, "no filter: the scan's own count");
    assert!(page.next.is_some(), "two rows remain");
}

/// A filter admits only its grades, `total` counts what it admits, and a matching row past the
/// first `limit` still fills the first page rather than leaving it empty.
#[test]
fn a_filter_fills_the_page_and_totals_what_it_admits() {
    let page = rank_and_page(
        collected(vec![
            hit("a.py", 1, Resolution::NameOnly),
            hit("b.py", 2, Resolution::NameOnly),
            hit("z.py", 3, Resolution::SameFile),
        ]),
        Some(ResolutionFilter::parse("same_file").expect("a grade")),
        0,
        1,
        "target",
        None,
    );
    assert_eq!(page.total, 1);
    assert_eq!(page.page.hits.len(), 1);
    assert_eq!(page.page.hits[0].path.to_string(), "z.py");
    assert!(page.next.is_none(), "the admitted row is the whole answer");
}
