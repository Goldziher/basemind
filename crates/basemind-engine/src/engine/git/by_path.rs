//! The `by_path` operation behind `git_log` with a directory `path` and `basemind git by-path`: a
//! cheap pickaxe that pages through the history a window of commits at a time. Split from
//! `log.rs` for the 1000-line per-file cap.

use super::common::{commit_to_view, git_history_if_fresh, head_sha, head_snapshot_id, require_git_repo};
use super::show::budget_commits_with_files;
use crate::engine::cursor::reject_zero_limit;
use crate::engine::error::EngineError;
use crate::engine::types::SPAN_LIMIT;
use crate::engine::types::git::{CommitView, FindCommitsByPathParams, FindCommitsByPathResponse};
use crate::engine::workspace::Workspace;
use crate::path::RelPath;

/// Set in a paged window's cursor offset when a commit on an earlier page matched.
pub(super) const MATCHED_EARLIER: u64 = 1 << 63;

/// Set in a paged window's cursor snapshot when its offset counts in the live walk's list. The
/// git-history index appends the commits a sync finds after the ones it holds, where the live walk
/// interleaves them by commit time, so an offset into one list is not an offset into the other, and
/// the index can come up between two pages.
pub(super) const LIVE_WALK: u32 = 1;

/// One page of [`by_path`].
pub(super) struct ByPathPage {
    pub(super) response: FindCommitsByPathResponse,
    /// A commit on this page or an earlier one matched.
    pub(super) matched: bool,
}

impl Workspace {
    /// `basemind git by-path`: a cheap pickaxe — regex over the changed **paths** of a bounded
    /// window of commits, never over patch text.
    pub fn git_by_path(&self, params: FindCommitsByPathParams) -> Result<FindCommitsByPathResponse, EngineError> {
        Ok(by_path(self, "git_by_path", params)?.response)
    }
}

/// Compiled-size ceiling for a client's `pattern`: far under the regex crate's 10 MiB default, so a
/// pattern like `(?:[a-z]{1000}){1000}` is refused before it costs memory.
const PATTERN_SIZE_LIMIT: usize = 256 * 1024;

/// `pattern` as a regex of bounded compiled size, or an invalid-argument error.
fn compile_pattern(pattern: &str) -> Result<regex::Regex, EngineError> {
    regex::RegexBuilder::new(pattern)
        .size_limit(PATTERN_SIZE_LIMIT)
        .build()
        .map_err(|e| EngineError::invalid_argument(format!("invalid regex: {e}")))
}

/// The page a cursor from another HEAD gets: empty, with `cursor_invalidated` set.
fn invalidated_page() -> ByPathPage {
    ByPathPage {
        response: FindCommitsByPathResponse {
            window_inspected: 0,
            commits_reached: 0,
            total_commits: None,
            unmatched: None,
            truncated: false,
            truncated_reason: None,
            commits: Vec::new(),
            files: Vec::new(),
            files_more: Vec::new(),
            next_cursor: None,
            budgeted: false,
            cursor_invalidated: true,
        },
        matched: true,
    }
}

/// One page of the history of the directory `dir` (a path ending in `/`), served from the git-history
/// index's per-path postings: every page but the last holds `limit` commits, however sparse the
/// directory's history is, and the cursor carries the ordinal of the last commit listed. `None`
/// when the index cannot answer (stale, still building, or the cursor belongs to the live walk), so
/// the caller walks the history live with [`by_path`].
pub(super) fn directory_page(
    ws: &Workspace,
    tool: &str,
    dir: &RelPath,
    params: &FindCommitsByPathParams,
) -> Result<Option<ByPathPage>, EngineError> {
    reject_zero_limit(tool, params.limit)?;
    let repo = require_git_repo(ws)?;
    let head = head_sha(repo)?;
    let snapshot = head_snapshot_id(&head) & !LIVE_WALK;
    let before = match params.cursor.as_ref() {
        Some(cursor) => {
            let (ord, issued) = cursor.decode_in_memory()?;
            if issued & LIVE_WALK != 0 {
                return Ok(None);
            }
            if issued != snapshot {
                return Ok(Some(invalidated_page()));
            }
            Some(u32::try_from(ord).map_err(|_| EngineError::invalid_argument("invalid cursor"))?)
        }
        None => None,
    };
    let Some(view) = git_history_if_fresh(ws, &head) else {
        return Ok(None);
    };
    let limit = params.limit.unwrap_or(50).min(500) as usize;
    let (found, more) = view
        .commits_under(dir, before, limit, params.include_files)
        .map_err(|e| EngineError::internal(format!("git history: {e}")))?;
    // Whether the directory has a history at all, not just in this span: a page after the last
    // match is still a page of a directory that exists. ~keep
    let matched = !view
        .commits_under(dir, None, 1, false)
        .map_err(|e| EngineError::internal(format!("git history: {e}")))?
        .0
        .is_empty();
    if !view.is_current() {
        return Ok(None);
    }
    let ords: Vec<u32> = found.iter().map(|(ord, _)| *ord).collect();
    let views = found
        .into_iter()
        .map(|(_, commit)| commit_to_view(commit, params.include_files))
        .collect();
    let (hits, files, files_more, budgeted) = budget_commits_with_files(views, params.max_tokens);
    let continues = more || hits.len() < ords.len();
    let next_cursor = continues
        .then(|| hits.len().checked_sub(1).and_then(|last| ords.get(last)))
        .flatten()
        .map(|ord| crate::engine::cursor::Cursor::encode_in_memory(u64::from(*ord), snapshot));
    Ok(Some(ByPathPage {
        matched,
        response: FindCommitsByPathResponse {
            window_inspected: u32::try_from(hits.len()).unwrap_or(u32::MAX),
            commits_reached: hits.len() as u64,
            total_commits: (before.is_none() && !continues).then_some(hits.len() as u64),
            unmatched: None,
            truncated: false,
            truncated_reason: None,
            commits: hits,
            files,
            files_more,
            budgeted,
            next_cursor,
            cursor_invalidated: false,
        },
    }))
}

/// One page inspects a window of commits, newest first, starting at the commit offset its cursor
/// carries. A window that ends before the history does hands back a cursor to the commit after it,
/// so every match is reachable however far back it lies; a page can then be short, or empty, and
/// still not be the last.
pub(super) fn by_path(ws: &Workspace, tool: &str, params: FindCommitsByPathParams) -> Result<ByPathPage, EngineError> {
    // A window or page of 0 makes no progress, and its cursor would hand back the same offset forever.
    reject_zero_limit(tool, params.limit)?;
    if params.window == Some(0) {
        return Err(EngineError::invalid_argument(format!(
            "`{tool}`: `window` must be at least 1; omit it for the default of 200 commits."
        )));
    }
    let repo = require_git_repo(ws)?;
    let re = compile_pattern(&params.pattern)?;
    let window = params.window.unwrap_or(200).min(1000) as usize;
    let limit = params.limit.unwrap_or(50).min(500) as usize;

    let head = head_sha(repo)?;
    let snapshot_of = |live: bool| (head_snapshot_id(&head) & !LIVE_WALK) | u32::from(live);

    let (start, matched_earlier, cursor_snapshot) = match params.cursor.as_ref() {
        Some(c) => {
            let (packed, snapshot_id) = c.decode_in_memory()?;
            if snapshot_id & !LIVE_WALK != snapshot_of(false) {
                return Ok(invalidated_page());
            }
            (
                usize::try_from(packed & !MATCHED_EARLIER).unwrap_or(usize::MAX),
                packed & MATCHED_EARLIER != 0,
                Some(snapshot_id),
            )
        }
        None => (0, false, None),
    };

    // One commit past the window is asked for, only to learn whether history continues beyond it.
    let fetch = window + 1;
    // ~keep A cursor cut from the live walk keeps paging it, so an index that catches up between two
    // ~keep pages does not cut the walk off; one cut from the index needs the index.
    let live_cursor = cursor_snapshot.is_some_and(|issued| issued & LIVE_WALK != 0);
    let view = git_history_if_fresh(ws, &head).filter(|_| !live_cursor);
    let counted = view.as_ref().map(|index| index.commit_count() as u64);
    let indexed = view
        .map(|index| index.recent_commits(start, fetch, true))
        .filter(|commits| !commits.is_empty());
    // The live walk knows no total without walking all of it.
    let total_commits = counted.filter(|_| indexed.is_some());
    let snapshot = snapshot_of(indexed.is_none());
    if cursor_snapshot.is_some_and(|issued| issued != snapshot) {
        return Err(crate::engine::cursor::walk_switched(tool));
    }
    let mut commits = match indexed {
        Some(commits) => commits,
        // Also the answer to an empty indexed lookup, which a failed forward returns as well. Only
        // this page's window has its files listed, and nothing is kept per page: a log cached under
        // its depth would be a new entry, walked again from HEAD, for every page.
        None => repo
            .log_window(&head, start, fetch, true)
            .map_err(|e| EngineError::internal(format!("log: {e}")))?,
    };
    // A history that ends exactly at the window is whole.
    let window_exhausted = commits.len() > window;
    commits.truncate(window);

    // Each hit with its commit's offset in the newest-first list, and the first hit `limit` left out.
    let mut offsets: Vec<usize> = Vec::new();
    let mut hits: Vec<CommitView> = Vec::new();
    let mut left_out: Option<usize> = None;
    for (index, c) in commits.iter().enumerate() {
        if !c.files.iter().any(|(p, _)| re.is_match(&p.to_str_lossy())) {
            continue;
        }
        if hits.len() >= limit {
            left_out = Some(start + index);
            break;
        }
        offsets.push(start + index);
        hits.push(commit_to_view(c.clone(), params.include_files));
    }
    let matched = matched_earlier || !offsets.is_empty();
    let (hits, files, files_more, budgeted) = budget_commits_with_files(hits, params.max_tokens);
    // The next page starts at the first hit this one left out, or past the window when the window
    // held no more hits and the history goes on.
    let next_offset = offsets
        .get(hits.len())
        .copied()
        .or(left_out)
        .or(window_exhausted.then_some(start + window));
    let window_edge = window_exhausted && left_out.is_none() && hits.len() == offsets.len();
    let carried = if matched { MATCHED_EARLIER } else { 0 };
    Ok(ByPathPage {
        response: FindCommitsByPathResponse {
            window_inspected: u32::try_from(commits.len()).unwrap_or(u32::MAX),
            commits_reached: next_offset.unwrap_or(start + commits.len()) as u64,
            total_commits,
            unmatched: None,
            truncated: window_edge,
            truncated_reason: window_edge.then_some((SPAN_LIMIT).to_string()),
            commits: hits,
            files,
            files_more,
            budgeted,
            next_cursor: next_offset
                .map(|offset| crate::engine::cursor::Cursor::encode_in_memory(offset as u64 | carried, snapshot)),
            cursor_invalidated: false,
        },
        matched,
    })
}

#[cfg(test)]
#[path = "by_path_tests.rs"]
mod tests;
