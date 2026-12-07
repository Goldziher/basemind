//! `basemind git churn`: the files changed most often in the last commits, ranked by commits or by
//! lines changed.
//!
//! The commits come with the lines each changed file gained and lost and the path a moved file came
//! from: stored in the git-history index when it holds HEAD, else computed for the window by a live
//! walk. A file moved inside the window is one row at its newest path, its earlier commits counted
//! under it, with the oldest path it had in `old_path`.

use ahash::{AHashMap, AHashSet};
use rayon::prelude::*;

use super::common::{git_history_if_fresh, head_sha, require_git_repo};
use super::hotspots::{Sort, ownership_by_weight, parse_sort};
use super::mailmap::{Mailmap, author_of};
use crate::engine::error::EngineError;
use crate::engine::timing::elapsed_us;
use crate::engine::types::git::{HotFileEntry, HotFilesParams, HotFilesResponse};
use crate::engine::workspace::Workspace;
use crate::git::{ChangeKind, CommitInfo, FileStat, Repo};
use crate::path::RelPath;

const WINDOW_DEFAULT: u32 = 200;
const WINDOW_MAX: u32 = 2000;
const TOP_K_DEFAULT: u32 = 20;
const TOP_K_MAX: u32 = 200;
/// Commits one task of the live walk computes the line counts of through a single repository handle.
const LIVE_STATS_BATCH: usize = 64;

/// A commit of the window with the statistics of the files it changed.
type StatCommit = (CommitInfo, Vec<FileStat>);

/// The `churn` operation: the top-K most-changed files in a recent window.
pub(super) fn run_churn(ws: &Workspace, params: HotFilesParams) -> Result<HotFilesResponse, EngineError> {
    let started = std::time::Instant::now();
    let sort = parse_sort("git_churn", params.sort.as_deref())?;
    let mailmap = params
        .mailmap
        .as_ref()
        .map(|rel| Mailmap::load(ws, rel, "git_churn"))
        .transpose()?;
    let repo = require_git_repo(ws)?;
    let window = params.window.unwrap_or(WINDOW_DEFAULT).min(WINDOW_MAX);
    let top_k = params.top_k.unwrap_or(TOP_K_DEFAULT).min(TOP_K_MAX) as usize;
    let head = head_sha(repo)?;
    let (commits, partial): (Vec<StatCommit>, bool) = match git_history_if_fresh(ws, &head) {
        Some(index) => (index.window_commits_with_stats(window as usize), false),
        None => (live_commits(ws, repo, &head, window)?, true),
    };

    let mut ranked = aggregate(&commits, mailmap.as_ref());
    let total_files_changed = ranked.len() as u32;
    ranked.sort_by(|a, b| order(sort, a, b));
    ranked.truncate(top_k);
    Ok(HotFilesResponse {
        window_inspected: window,
        total_files_changed,
        files: ranked,
        partial,
        elapsed_us: elapsed_us(started),
    })
}

/// The window's commits by a live walk, with their line counts computed in parallel.
fn live_commits(ws: &Workspace, repo: &Repo, head: &str, window: u32) -> Result<Vec<StatCommit>, EngineError> {
    let log = ws
        .git_cache
        .log(repo, head, None, window, true)
        .map_err(|e| EngineError::internal(format!("log: {e}")))?;
    let shas: Vec<String> = log.iter().map(|commit| commit.sha.clone()).collect();
    let stats = live_stats(repo, &shas);
    Ok(log.iter().cloned().zip(stats).collect())
}

/// The [`FileStat`]s of each of `shas`, in that order, computed in parallel through one repository
/// handle per batch. A commit without records pairs with an empty list.
pub(super) fn live_stats(repo: &Repo, shas: &[String]) -> Vec<Vec<FileStat>> {
    shas.par_chunks(LIVE_STATS_BATCH)
        .flat_map(|batch| {
            let shas: Vec<&str> = batch.iter().map(String::as_str).collect();
            repo.commit_records_with_stats(&shas)
                .into_iter()
                .map(|record| record.map(|(_, stats)| stats).unwrap_or_default())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// One file's numbers over the window.
#[derive(Default)]
struct Tally {
    commits: u32,
    added: u32,
    modified: u32,
    deleted: u32,
    lines: u64,
    /// Per author, the lines they changed in the file, or 1 for a commit that changed none.
    authors: AHashMap<String, u64>,
}

/// One row per file from `commits` (newest first). Walking from the newest, a commit that moves a
/// file names its old path; the commits before it that touch the old path belong to the new one.
/// `mailmap` folds the emails one person committed under onto one owner.
fn aggregate(commits: &[StatCommit], mailmap: Option<&Mailmap>) -> Vec<HotFileEntry> {
    let mut renamed_to: AHashMap<RelPath, RelPath> = AHashMap::new();
    let mut oldest_path: AHashMap<RelPath, RelPath> = AHashMap::new();
    let mut tallies: AHashMap<RelPath, Tally> = AHashMap::new();
    for (commit, stats) in commits {
        let author = author_of(commit, mailmap);
        let stat_of: AHashMap<&RelPath, &FileStat> = stats.iter().map(|stat| (&stat.path, stat)).collect();
        // A move lists its source as deleted; the file is the destination's, not a deleted one.
        let sources: AHashSet<&RelPath> = stats.iter().filter_map(|stat| stat.renamed_from.as_ref()).collect();
        for (path, kind) in &commit.files {
            if *kind == ChangeKind::Deleted && sources.contains(path) {
                continue;
            }
            let stat = stat_of.get(path).copied();
            let name = renamed_to.get(path).unwrap_or(path).clone();
            let changed = stat.map_or(0, |stat| u64::from(stat.added) + u64::from(stat.removed));
            let tally = tallies.entry(name.clone()).or_default();
            tally.commits += 1;
            match kind {
                ChangeKind::Added => tally.added += 1,
                ChangeKind::Modified | ChangeKind::Renamed => tally.modified += 1,
                ChangeKind::Deleted => tally.deleted += 1,
            }
            tally.lines += changed;
            *tally.authors.entry(author.clone()).or_default() += changed.max(1);
            if let Some(from) = stat.and_then(|stat| stat.renamed_from.as_ref()) {
                renamed_to.insert(from.clone(), name.clone());
                oldest_path.insert(name, from.clone());
            }
        }
    }
    tallies
        .into_iter()
        .map(|(path, tally)| HotFileEntry {
            old_path: oldest_path.remove(&path),
            path,
            commits_touching: tally.commits,
            added: tally.added,
            modified: tally.modified,
            deleted: tally.deleted,
            lines_changed: u32::try_from(tally.lines).unwrap_or(u32::MAX),
            ownership: ownership_by_weight(tally.authors.iter().map(|(author, weight)| (author, *weight))),
        })
        .collect()
}

/// The ranking of two rows: by commits then path, or by lines then commits then path.
fn order(sort: Sort, a: &HotFileEntry, b: &HotFileEntry) -> std::cmp::Ordering {
    let by_commits = b.commits_touching.cmp(&a.commits_touching);
    let ranked = match sort {
        Sort::Commits => by_commits,
        Sort::Lines => b.lines_changed.cmp(&a.lines_changed).then(by_commits),
    };
    ranked.then_with(|| a.path.cmp(&b.path))
}

#[cfg(test)]
#[path = "churn_tests.rs"]
mod tests;
