//! `basemind git hotspots` (#134, ADR-0047): the files where change frequency and size coincide.
//!
//! Six signals per file, each a raw number: commits and distinct authors in a window (the
//! git-history index, else a bounded live walk), lines (the file map), symbol count and the longest
//! function (the outline), and importers (the import graph's in-degree). The population ranked is
//! every indexed file in scope that a commit in the window touched; a file is reported when two or
//! more of its signals are in that signal's top slice. Each row also carries `lines_changed`, the
//! lines the window's commits added and removed (the same per-commit counts `git churn` reads).
//! There is no composite score: rows sort by how many signals coincide, then by commits (or by
//! lines changed with `sort: lines`). Branch or nesting counts are not among the file signals.
//!
//! `--granularity symbol` (ADR-0060) ranks the function-like symbols of those files instead, with
//! per-symbol churn from a bounded history walk; [`super::hotspots_symbol`] holds it.

use ahash::{AHashMap, AHashSet};
use rayon::prelude::*;

use super::common::{git_history_if_fresh, head_sha, require_git_repo};
use super::mailmap::Mailmap;
use crate::engine::error::EngineError;
use crate::engine::files::indexed_file;
use crate::engine::freshness;
use crate::engine::import_graph::{Tiers, import_graph};
use crate::engine::timing::elapsed_us;
use crate::engine::types::UNINDEXED_SCAN;
use crate::engine::types::git::{HotspotRow, HotspotThresholds, HotspotsParams, HotspotsResponse, Ownership};
use crate::engine::workspace::Workspace;
use crate::extract::SymbolKind;
use crate::git::{CommitInfo, FileStat};
use crate::path::RelPath;

/// The window when the caller names none.
const SINCE_DEFAULT: &str = "90d";
/// Each signal's top slice, as a percentage of the files ranked.
pub(super) const SLICE_PERCENT: u32 = 10;
/// Rows returned when the caller names no `limit`, and the most returned.
const LIMIT_DEFAULT: u32 = 20;
const LIMIT_MAX: u32 = 200;
/// The share of a file's commits, as a percentage, that the authors counted in its bus factor
/// together make up.
const BUS_FACTOR_PERCENT: u64 = 80;
/// Signals a file must have in their top slice to be reported.
const SIGNALS_MIN: usize = 2;
/// Commits the indexed walk inspects before it stops with `truncated_reason: "commit_cap"`.
const INDEXED_COMMIT_CAP: usize = 20_000;
/// Commits the live walk (no fresh git-history index) inspects: it diffs every commit it reads.
const LIVE_COMMIT_CAP: usize = 1_000;
/// Commits fetched from the index per round.
const CHUNK: usize = 500;
/// Consecutive commits made before the window that end the walk. The walk is newest first by commit
/// time, which clock skew can leave out of order, so one such commit does not. A commit authored
/// before the window but made in it (a rebased or cherry-picked commit keeps its author date) is not
/// counted, and does not end the walk either.
const OUT_OF_WINDOW_RUN: usize = 50;
pub(super) const SECS_PER_DAY: i64 = 86_400;

impl Workspace {
    /// `basemind git hotspots`: files where two or more change and size signals are in their top
    /// slice.
    pub fn git_hotspots(&self, p: HotspotsParams) -> Result<HotspotsResponse, EngineError> {
        run_hotspots(self, p, false)
    }

    /// `git hotspots` over the default window with every ranked row, not the first `limit`: a
    /// lookup of one file's row (`code explain`), which must not mistake a low rank for none.
    pub(crate) fn git_hotspots_all(&self) -> Result<HotspotsResponse, EngineError> {
        let p = HotspotsParams {
            since: None,
            until: None,
            rev: None,
            path: None,
            limit: None,
            granularity: None,
            sort: None,
            mailmap: None,
        };
        run_hotspots(self, p, true)
    }
}

/// `<N>d`, `<N>w` or `<N>y` as seconds.
pub(super) fn parse_since(since: &str) -> Result<i64, EngineError> {
    let refuse = || {
        EngineError::invalid_argument(format!(
            "`git_hotspots`: `since` must be a count of days, weeks or years such as `90d`, `12w` or `1y`, not `{since}`"
        ))
    };
    let unit = since.chars().last().ok_or_else(refuse)?;
    let days_per_unit = match unit {
        'd' => 1,
        'w' => 7,
        'y' => 365,
        _ => return Err(refuse()),
    };
    let count: i64 = since[..since.len() - 1].parse().map_err(|_| refuse())?;
    if count < 1 {
        return Err(refuse());
    }
    count.checked_mul(days_per_unit * SECS_PER_DAY).ok_or_else(refuse)
}

/// What the commits of the window say about each path they touched.
#[derive(Default)]
pub(super) struct Window {
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) commits: u32,
    /// Commits and the commits of each author per path.
    pub(super) per_path: AHashMap<RelPath, (u32, AHashMap<String, u32>)>,
    /// Per path, the lines the window's commits added and removed there, a file moved in the window
    /// counted under its newest path. Empty unless the walk was asked for line counts.
    pub(super) lines_changed: AHashMap<RelPath, u32>,
    /// Whether [`Window::add`] also records each commit's files in [`Window::commit_files`].
    keep_files: bool,
    /// Whether [`Window::add`] also records each commit's sha in [`Window::commit_shas`].
    keep_shas: bool,
    /// Whether the window was walked live (no git-history index answered for HEAD).
    pub(super) partial: bool,
    /// Per commit in the window, its author time and the files it changed; kept when asked
    /// (`git cochange` pairs files within a commit) and by the line tally, which rebuilds the
    /// per-path counts from them.
    pub(super) commit_files: Vec<(i64, Vec<RelPath>)>,
    /// The sha of each commit of [`Window::commit_files`], in the same order.
    pub(super) commit_shas: Vec<String>,
    /// The author of each commit of [`Window::commit_files`], in the same order: the lowercased
    /// email, or the name when it has none.
    pub(super) commit_authors: Vec<String>,
    /// Whether [`Window::commit_files`] names a file moved in the window by its newest path.
    pub(super) renames_followed: bool,
    /// Per path a commit of the window moved a file from, the path it moved to (its newest).
    pub(super) renamed_to: AHashMap<RelPath, RelPath>,
    pub(super) truncated_reason: Option<&'static str>,
}

impl Window {
    fn add(&mut self, commit: CommitInfo) {
        self.commits += 1;
        let author = author_key(&commit);
        if self.keep_files {
            let files = commit.files.iter().map(|(path, _)| path.clone()).collect();
            self.commit_files.push((commit.author_time_unix, files));
            self.commit_authors.push(author.clone());
        }
        if self.keep_shas {
            self.commit_shas.push(commit.sha.clone());
        }
        for (path, _) in commit.files {
            let (commits, authors) = self.per_path.entry(path).or_default();
            *commits += 1;
            *authors.entry(author.clone()).or_default() += 1;
        }
    }

    /// Tally each path's added and removed lines from `stats_of`, which gives a commit's file
    /// statistics by sha; the calls arrive in [`Window::commit_shas`] order, so a file moved in the
    /// window can be followed from its old path to its newest, and rebuild the per-path commit and
    /// author counts under those newest paths. Call it once, after the walk, with the walk's files
    /// kept ([`Window::commit_files`] and [`Window::commit_authors`]).
    pub(super) fn tally_lines(&mut self, mut stats_of: impl FnMut(&str) -> Vec<FileStat>) {
        let mut renamed_to: AHashMap<RelPath, RelPath> = AHashMap::new();
        let mut lines: AHashMap<RelPath, u64> = AHashMap::new();
        for sha in &self.commit_shas {
            for stat in stats_of(sha) {
                let path = renamed_to.get(&stat.path).cloned().unwrap_or_else(|| stat.path.clone());
                *lines.entry(path.clone()).or_default() += u64::from(stat.added) + u64::from(stat.removed);
                if let Some(from) = stat.renamed_from {
                    renamed_to.insert(from, path);
                }
            }
        }
        self.lines_changed = lines
            .into_iter()
            .map(|(path, lines)| (path, u32::try_from(lines).unwrap_or(u32::MAX)))
            .collect();
        // Rebuild the per-path counts: a file renamed in the window must count its old-path commits
        // under its newest path, and a rename commit lists both the source and the destination, so
        // folding the counts `add` made would count that commit twice. `renamed_to` is complete and
        // already transitive after the newest-first walk above.
        debug_assert_eq!(self.commit_files.len(), self.commit_shas.len());
        let mut per_path: AHashMap<RelPath, (u32, AHashMap<String, u32>)> = AHashMap::new();
        for ((_, files), author) in self.commit_files.iter().zip(&self.commit_authors) {
            let mut named: Vec<&RelPath> = files.iter().map(|path| renamed_to.get(path).unwrap_or(path)).collect();
            named.sort_unstable();
            named.dedup();
            for path in named {
                let (commits, authors) = per_path.entry(path.clone()).or_default();
                *commits += 1;
                *authors.entry(author.clone()).or_default() += 1;
            }
        }
        self.per_path = per_path;
    }
}

/// Walk `fetch(skip, take)` (newest first by commit time, with files) for the commits authored in
/// the `span` seconds up to `end`, both ends included, until a run of commits made before the window
/// or `cap` commits. A commit authored after `end` is skipped without ending the walk.
/// `committed` is a commit's commit time, read only for those authored before the window. `lines`
/// makes the walk keep each commit's sha, so [`Window::tally_lines`] can read its statistics.
fn collect_window(
    mut fetch: impl FnMut(usize, usize) -> Vec<CommitInfo>,
    committed: impl Fn(&CommitInfo) -> Option<i64>,
    end: i64,
    span: i64,
    cap: usize,
    keep_files: bool,
    lines: bool,
) -> Window {
    let mut window = Window {
        start: end.saturating_sub(span),
        end,
        // The line tally rebuilds the per-path counts from each commit's files, so it keeps them.
        keep_files: keep_files || lines,
        keep_shas: keep_files || lines,
        ..Window::default()
    };
    let mut inspected = 0usize;
    let mut out_run = 0usize;
    loop {
        let take = CHUNK.min(cap - inspected);
        let chunk = fetch(inspected, take);
        let fetched = chunk.len();
        for commit in chunk {
            // Authored after the window's end (HEAD's commit time): made in the window, not of it.
            if commit.author_time_unix > window.end {
                out_run = 0;
                continue;
            }
            if commit.author_time_unix >= window.start {
                out_run = 0;
                window.add(commit);
                continue;
            }
            if committed(&commit).unwrap_or(commit.author_time_unix) >= window.start {
                out_run = 0;
                continue;
            }
            out_run += 1;
            if out_run >= OUT_OF_WINDOW_RUN {
                return window;
            }
        }
        inspected += fetched;
        if fetched < take {
            return window;
        }
        if inspected >= cap {
            window.truncated_reason = Some("commit_cap");
            return window;
        }
    }
}

/// The window's commits from the git-history index when it holds HEAD as a tip, else a live walk of at
/// most [`LIVE_COMMIT_CAP`] commits (with `partial` set, and `lines` computed from the live diffs).
pub(super) fn window_of(ws: &Workspace, span: i64, keep_files: bool) -> Result<Window, EngineError> {
    window_ending(ws, span, keep_files, true, false, WindowEnd::Head)
}

/// The commits of the window read from the git-history index alone, when the index holds `head` as
/// an ordered tip. `None` when it does not: a live walk is not history the index can answer for, so
/// a caller that needs history as evidence does not claim it. `end` is the window's last second.
/// `follow_renames` names each commit's files by the newest path in the window, at one file-stats
/// read per commit; it applies only when `keep_files` is set. `lines` tallies each path's changed
/// lines from the same per-commit statistics.
pub(super) fn indexed_window(
    ws: &Workspace,
    head: &str,
    end: i64,
    span: i64,
    keep_files: bool,
    follow_renames: bool,
    lines: bool,
) -> Option<Window> {
    let repo = ws.repo.as_deref()?;
    let index = git_history_if_fresh(ws, head)?;
    let committed = |commit: &CommitInfo| repo.commit_time(&commit.sha);
    let mut window = collect_window(
        |skip, take| index.recent_commits(skip, take, true),
        committed,
        end,
        span,
        INDEXED_COMMIT_CAP,
        keep_files,
        lines,
    );
    if keep_files && follow_renames {
        window.follow_renames(|sha| index.file_stats_of(sha));
    }
    if lines {
        let stats = index.file_stats_for(&window.commit_shas);
        let mut stats = stats.into_iter();
        window.tally_lines(|_| stats.next().unwrap_or_default());
    }
    Some(window)
}

/// Where a window ends.
pub(super) enum WindowEnd<'a> {
    /// At HEAD's commit time.
    Head,
    /// At the last second of a UTC day, as Unix seconds.
    At(i64),
    /// At the commit time of a revision.
    Rev(&'a str),
}

/// [`window_of`] ending at `end` instead of HEAD's commit time. The walk still starts at the tips
/// and skips the commits authored after the end, so a window far behind HEAD reads more commits
/// before it reaches its own. `follow_renames` rewrites each kept commit's files to the newest path
/// of a file the window moved (the git-history index must answer for it). `lines` tallies each
/// path's changed lines; the live walk diffs the window's commits for it and sets `partial`.
pub(super) fn window_ending(
    ws: &Workspace,
    span: i64,
    keep_files: bool,
    follow_renames: bool,
    lines: bool,
    end: WindowEnd<'_>,
) -> Result<Window, EngineError> {
    let repo = require_git_repo(ws)?;
    let head = head_sha(repo)?;
    let end = match end {
        WindowEnd::Head => repo
            .commit_time(&head)
            .ok_or_else(|| EngineError::internal(format!("HEAD {head}: no commit time")))?,
        WindowEnd::At(end) => end,
        WindowEnd::Rev(rev) => {
            let sha = repo.resolve_rev(rev).map_err(|e| {
                EngineError::invalid_argument(format!("`git_hotspots`: `rev` does not name a revision: {e}"))
            })?;
            repo.commit_time(&sha)
                .ok_or_else(|| EngineError::invalid_argument(format!("`git_hotspots`: `rev` {rev} is not a commit")))?
        }
    };
    let committed = |commit: &CommitInfo| repo.commit_time(&commit.sha);
    if let Some(window) = indexed_window(ws, &head, end, span, keep_files, follow_renames, lines) {
        return Ok(window);
    }
    let log = ws
        .git_cache
        .log(repo, &head, None, LIVE_COMMIT_CAP as u32, true)
        .map_err(|e| EngineError::internal(format!("log: {e}")))?;
    let mut window = collect_window(
        |skip, take| log.iter().skip(skip).take(take).cloned().collect(),
        committed,
        end,
        span,
        LIVE_COMMIT_CAP,
        keep_files,
        lines,
    );
    window.partial = true;
    if lines {
        let stats = super::churn::live_stats(repo, &window.commit_shas);
        let mut stats = stats.into_iter();
        window.tally_lines(|_| stats.next().unwrap_or_default());
    }
    if window.truncated_reason.is_some() {
        window.truncated_reason = Some(UNINDEXED_SCAN);
    }
    Ok(window)
}

/// How a commit's author is told from another: the lowercased email, the name when it has none.
pub(super) fn author_key(commit: &CommitInfo) -> String {
    if commit.author_email.is_empty() {
        commit.author.clone()
    } else {
        commit.author_email.to_lowercase()
    }
}

/// The author shares of one file from each author's commit count.
fn ownership(commits_by_author: &AHashMap<String, u32>) -> Ownership {
    ownership_by_weight(commits_by_author.iter().map(|(author, n)| (author, u64::from(*n))))
}

/// The author shares of one file from the weight each author's changes carry: commits for
/// `git hotspots`, changed lines for `git churn`. Authors with no weight are not counted.
pub(super) fn ownership_by_weight<'a>(weights: impl Iterator<Item = (&'a String, u64)>) -> Ownership {
    let mut ranked: Vec<(&String, u64)> = weights.filter(|(_, weight)| *weight > 0).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let total: u64 = ranked.iter().map(|(_, weight)| *weight).sum();
    let Some((top_author, top)) = ranked.first().copied() else {
        return Ownership::default();
    };
    let mut covered = 0u64;
    let bus_factor = ranked
        .iter()
        .take_while(|(_, weight)| {
            let reached = covered * 100 >= total * BUS_FACTOR_PERCENT;
            covered += *weight;
            !reached
        })
        .count();
    Ownership {
        top_author: top_author.clone(),
        top_share: ((top * 100 + total / 2) / total) as u32,
        bus_factor: bus_factor as u32,
    }
}

/// The per-file numbers a hotspot row reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Signals {
    commits: u32,
    lines_changed: u32,
    authors: u32,
    lines: u32,
    symbols: u32,
    longest_function: Option<u32>,
    longest_function_at: Option<String>,
    importers: Option<u32>,
    ownership: Ownership,
}

/// The signal names, in the order rows list them.
const SIGNAL_NAMES: [&str; 6] = [
    "commits",
    "authors",
    "lines",
    "symbols",
    "longest_function",
    "importers",
];

impl Signals {
    fn values(&self) -> [Option<u32>; 6] {
        [
            Some(self.commits),
            Some(self.authors),
            Some(self.lines),
            Some(self.symbols),
            self.longest_function,
            self.importers,
        ]
    }
}

/// What ranks the rows: commits, or the lines changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sort {
    Commits,
    Lines,
}

/// `sort`, defaulting to commits. `tool` names the caller in the refusal, in the tool's MCP spelling.
pub(super) fn parse_sort(tool: &str, sort: Option<&str>) -> Result<Sort, EngineError> {
    match sort {
        None | Some("commits") => Ok(Sort::Commits),
        Some("lines") => Ok(Sort::Lines),
        Some(other) => Err(EngineError::invalid_argument(format!(
            "`{tool}`: `sort` must be `commits` or `lines`, not `{other}`"
        ))),
    }
}

/// The smallest value of a signal's top slice: the values held by at most `percent` of the files
/// (at least one file). A tie that would overflow the slice is left out whole, so a value most files
/// share (a one-author repository's `authors`) marks none of them; `None` when no value qualifies
/// or the qualifying value is zero.
pub(super) fn threshold(values: impl Iterator<Item = u32>, percent: u32) -> Option<u32> {
    let mut values: Vec<u32> = values.collect();
    values.sort_unstable_by(|a, b| b.cmp(a));
    let mut cut = (values.len() * percent as usize).div_ceil(100).max(1).min(values.len());
    while cut > 0 && cut < values.len() && values[cut - 1] == values[cut] {
        cut -= 1;
    }
    let at = *values.get(cut.checked_sub(1)?)?;
    (at > 0).then_some(at)
}

/// Rank `files`: each signal's threshold over the files that measured it, then the files with
/// [`SIGNALS_MIN`] or more signals at or above their threshold, sorted by how many coincide, then by
/// commits (by lines changed, then commits, with [`Sort::Lines`]), lines and path.
fn rank(files: Vec<(RelPath, Signals)>, percent: u32, sort: Sort) -> (HotspotThresholds, Vec<HotspotRow>) {
    let mut cuts = [None; 6];
    for (i, cut) in cuts.iter_mut().enumerate() {
        *cut = threshold(files.iter().filter_map(|(_, s)| s.values()[i]), percent);
    }
    let mut rows: Vec<HotspotRow> = files
        .into_iter()
        .filter_map(|(path, s)| {
            let signals: Vec<&'static str> = s
                .values()
                .iter()
                .zip(cuts)
                .zip(SIGNAL_NAMES)
                .filter(|((value, cut), _)| matches!((value, cut), (Some(v), Some(c)) if v >= c))
                .map(|(_, name)| name)
                .collect();
            (signals.len() >= SIGNALS_MIN).then_some(HotspotRow {
                path,
                signals: (signals).iter().map(|s| s.to_string()).collect(),
                commits: s.commits,
                lines_changed: s.lines_changed,
                authors: s.authors,
                lines: s.lines,
                symbols: s.symbols,
                longest_function: s.longest_function,
                longest_function_at: s.longest_function_at,
                importers: s.importers,
                ownership: s.ownership,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        let ranked = b.signals.len().cmp(&a.signals.len()).then_with(|| match sort {
            Sort::Commits => b.commits.cmp(&a.commits),
            Sort::Lines => b.lines_changed.cmp(&a.lines_changed).then(b.commits.cmp(&a.commits)),
        });
        ranked.then(b.lines.cmp(&a.lines)).then_with(|| a.path.cmp(&b.path))
    });
    let [commits, authors, lines, symbols, longest_function, importers] = cuts;
    let thresholds = HotspotThresholds {
        commits,
        authors,
        lines,
        symbols,
        longest_function,
        importers,
    };
    (thresholds, rows)
}

/// Whether `path` is `scope` or lies under it.
pub(super) fn in_scope(path: &RelPath, scope: Option<&[u8]>) -> bool {
    let Some(scope) = scope else { return true };
    let path = path.as_bytes();
    path == scope || (path.starts_with(scope) && path.get(scope.len()) == Some(&b'/'))
}

/// 1-based line of the byte at `offset`, from the sorted offsets of every newline in the file.
fn line_of(newlines: &[usize], offset: usize) -> u32 {
    newlines.partition_point(|newline| *newline < offset) as u32 + 1
}

/// The longest function or method of `symbols` over `source`: its line count and `name:line`.
fn longest_function(symbols: &[crate::extract::Symbol], source: &[u8]) -> Option<(u32, String)> {
    let newlines: Vec<usize> = memchr::memchr_iter(b'\n', source).collect();
    symbols
        .iter()
        .filter(|s| matches!(s.kind, SymbolKind::Function | SymbolKind::Method))
        .map(|s| {
            let first = line_of(&newlines, s.start_byte as usize);
            let last = line_of(&newlines, (s.end_byte as usize).saturating_sub(1)).max(first);
            (last - first + 1, s, first)
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.2.cmp(&a.2)))
        .map(|(lines, s, first)| (lines, format!("{}:{first}", s.name)))
}

/// One candidate between the store read and the file read.
struct Candidate {
    path: RelPath,
    signals: Signals,
    outline: Option<(
        std::path::PathBuf,
        crate::store::FileEntry,
        std::sync::Arc<crate::extract::FileMapL1>,
    )>,
}

/// The window end `until` (a UTC day) or `rev` names; HEAD's commit time when neither is given.
fn window_end<'a>(until: Option<&str>, rev: Option<&'a str>) -> Result<WindowEnd<'a>, EngineError> {
    match (until, rev) {
        (Some(_), Some(_)) => Err(EngineError::invalid_argument(
            "`git_hotspots`: give `until` or `rev`, not both: each one ends the window",
        )),
        (Some(until), None) => super::search::parse_date(until.trim())
            .map(|day| WindowEnd::At(day + SECS_PER_DAY - 1))
            .ok_or_else(|| {
                EngineError::invalid_argument(format!(
                    "`git_hotspots`: `until` must be a day such as `2026-01-31`, not `{until}`"
                ))
            }),
        (None, Some(rev)) => Ok(WindowEnd::Rev(rev)),
        (None, None) => Ok(WindowEnd::Head),
    }
}

/// What `git hotspots` ranks: files (default) or their function-like symbols.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Granularity {
    File,
    Symbol,
}

impl Granularity {
    fn parse(value: Option<&str>) -> Result<Self, EngineError> {
        match value.map(str::trim) {
            None | Some("file") => Ok(Self::File),
            Some("symbol") => Ok(Self::Symbol),
            Some(other) => Err(EngineError::invalid_argument(format!(
                "`git_hotspots`: `granularity` must be `file` or `symbol`, not `{other}`"
            ))),
        }
    }
}

/// The parsed arguments both granularities share.
pub(super) struct Shared<'a> {
    pub(super) since: &'a str,
    pub(super) span: i64,
    pub(super) limit: usize,
    pub(super) scope: Option<&'a [u8]>,
    pub(super) every_row: bool,
    pub(super) started: std::time::Instant,
    pub(super) notes: Vec<String>,
}

fn run_hotspots(ws: &Workspace, p: HotspotsParams, every_row: bool) -> Result<HotspotsResponse, EngineError> {
    let started = std::time::Instant::now();
    let since = p.since.unwrap_or_else(|| SINCE_DEFAULT.to_string());
    let span = parse_since(&since)?;
    let limit = match p.limit {
        Some(0) => {
            return Err(EngineError::invalid_argument(
                "`git_hotspots`: `limit` must be at least 1; omit it for the default of 20 rows.",
            ));
        }
        Some(limit) => limit.min(LIMIT_MAX),
        None => LIMIT_DEFAULT,
    } as usize;
    let scope: Option<Vec<u8>> = p.path.as_ref().map(|path| {
        let mut bytes = path.as_bytes().to_vec();
        while bytes.last() == Some(&b'/') {
            bytes.pop();
        }
        bytes
    });
    let scope = scope.as_deref().filter(|scope| !scope.is_empty() && *scope != b".");
    let granularity = Granularity::parse(p.granularity.as_deref())?;
    let sort = parse_sort("git_hotspots", p.sort.as_deref())?;
    if granularity == Granularity::Symbol && p.sort.is_some() {
        return Err(EngineError::invalid_argument(
            "`git_hotspots`: `sort` ranks file rows; omit it with `granularity: symbol`",
        ));
    }
    if granularity == Granularity::Symbol && p.mailmap.is_some() {
        return Err(EngineError::invalid_argument(
            "`git_hotspots`: `mailmap` folds file ownership; omit it with `granularity: symbol`",
        ));
    }

    let end = window_end(p.until.as_deref(), p.rev.as_deref())?;
    let moved = !matches!(end, WindowEnd::Head);
    let mut notes = Vec::new();
    if moved {
        notes.push(
            "the window ends before HEAD: lines, symbols, the longest function and importers are read from \
             the current index, not as of the window's end"
                .to_string(),
        );
    }
    match granularity {
        Granularity::File => run_file_hotspots(
            ws,
            Shared {
                since: &since,
                span,
                limit,
                scope,
                every_row,
                started,
                notes,
            },
            sort,
            p.mailmap.as_ref(),
            end,
        ),
        Granularity::Symbol => super::hotspots_symbol::run_symbol_hotspots(
            ws,
            Shared {
                since: &since,
                span,
                limit,
                scope,
                every_row,
                started,
                notes,
            },
            end,
        ),
    }
}

fn run_file_hotspots(
    ws: &Workspace,
    shared: Shared<'_>,
    sort: Sort,
    mailmap: Option<&RelPath>,
    end: WindowEnd<'_>,
) -> Result<HotspotsResponse, EngineError> {
    let Shared {
        since,
        span,
        limit,
        scope,
        every_row,
        started,
        mut notes,
    } = shared;
    let mailmap = mailmap.map(|rel| Mailmap::load(ws, rel, "git_hotspots")).transpose()?;
    let window = window_ending(ws, span, false, false, true, end)?;
    // Built before the store read below: building takes that lock itself.
    let graph = match import_graph(ws) {
        Ok(graph) => Some(graph),
        Err(error) => {
            notes.push(format!("importers not measured: {error}"));
            None
        }
    };
    let resolvable: AHashSet<&str> = graph
        .iter()
        .flat_map(|graph| graph.coverage().languages.iter())
        .filter(|language| language.resolver)
        .map(|language| language.language.as_str())
        .collect();
    if graph
        .as_ref()
        .is_some_and(|graph| graph.coverage().any_resolvable() && !graph.probes_complete())
    {
        notes.push("importers are partial: the index has not probed every file's imports yet".to_string());
    }

    let cache = ws.cache.load_full();
    let mut no_resolver: AHashSet<String> = AHashSet::new();
    let candidates: Vec<Candidate> = {
        let store = ws.store_read();
        window
            .per_path
            .iter()
            .filter(|(path, _)| in_scope(path, scope))
            .filter_map(|(path, (commits, authors))| {
                let entry = store.lookup(path)?;
                let importers = match &graph {
                    Some(graph) if resolvable.contains(entry.language.as_str()) => Some(
                        path.as_str()
                            .and_then(|path| graph.node(path))
                            .map_or(0, |node| graph.in_degree(node, Tiers::RUNTIME) as u32),
                    ),
                    Some(_) => {
                        no_resolver.insert(entry.language.clone());
                        None
                    }
                    None => None,
                };
                let outline = freshness::indexed_outline(&store, &cache, path).and_then(|(entry, l1)| {
                    indexed_file(ws, &store, "git_hotspots", path)
                        .ok()
                        .map(|file| (file, entry, l1))
                });
                let folded;
                let authors = match &mailmap {
                    Some(mailmap) => {
                        folded = mailmap.fold(authors);
                        &folded
                    }
                    None => authors,
                };
                Some(Candidate {
                    path: path.clone(),
                    signals: Signals {
                        commits: *commits,
                        lines_changed: window.lines_changed.get(path).copied().unwrap_or(0),
                        authors: authors.len() as u32,
                        ownership: ownership(authors),
                        lines: entry.lines,
                        symbols: outline.as_ref().map_or(0, |(_, _, l1)| l1.symbols.len() as u32),
                        importers,
                        ..Signals::default()
                    },
                    outline,
                })
            })
            .collect()
    };
    if !no_resolver.is_empty() {
        let mut languages: Vec<String> = no_resolver.into_iter().collect();
        languages.sort();
        notes.push(format!(
            "importers not measured for {}: no import resolver reads these languages",
            languages.join(", ")
        ));
    }

    let max_bytes = ws.config.scan.max_file_bytes;
    let files: Vec<(RelPath, Signals)> = candidates
        .into_par_iter()
        .map(|candidate| {
            let mut signals = candidate.signals;
            if let Some((file, entry, l1)) = candidate.outline
                && let Ok(live) = freshness::load(&file, (&entry).into(), max_bytes)
                && live.fresh
            {
                let (lines, at) = longest_function(&l1.symbols, &live.bytes).unzip();
                signals.longest_function = Some(lines.unwrap_or(0));
                signals.longest_function_at = at;
            }
            (candidate.path, signals)
        })
        .collect();

    let files_considered = files.len() as u32;
    let (thresholds, mut rows) = rank(files, SLICE_PERCENT, sort);
    let total = rows.len() as u32;
    if !every_row {
        rows.truncate(limit);
    }
    Ok(HotspotsResponse {
        since: since.to_string(),
        window_start: window.start,
        window_end: window.end,
        commits: window.commits,
        files_considered,
        slice_percent: SLICE_PERCENT,
        thresholds,
        total,
        files: rows,
        symbols: Vec::new(),
        symbol_thresholds: None,
        truncated: window.truncated_reason.is_some(),
        truncated_reason: (window.truncated_reason).map(str::to_string),
        notes,
        partial: window.partial,
        elapsed_us: elapsed_us(started),
    })
}

#[cfg(test)]
#[path = "hotspots_tests.rs"]
mod tests;
