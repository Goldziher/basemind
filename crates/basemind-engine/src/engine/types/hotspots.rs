//! Types of `basemind git hotspots` (CLI-only, ADR-0047).

use serde::{Deserialize, Serialize};

use crate::path::RelPath;

/// Arguments of `basemind git hotspots` (CLI-only, ADR-0047).
#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HotspotsParams {
    /// Window length: `<N>d`, `<N>w` or `<N>y`; default `90d`. It ends at HEAD's commit time unless
    /// `until` or `rev` moves it.
    #[serde(default)]
    pub since: Option<String>,
    /// End the window at the end of this UTC day (`YYYY-MM-DD`) instead of at HEAD's commit time.
    /// Not with `rev`.
    #[serde(default)]
    pub until: Option<String>,
    /// End the window at the commit time of this revision instead of HEAD's. Not with `until`.
    #[serde(default)]
    pub rev: Option<String>,
    /// Only files at this path or under this directory.
    #[serde(default)]
    pub path: Option<RelPath>,
    /// Rows returned; default 20, at most 200.
    #[serde(default)]
    pub limit: Option<u32>,
    /// `file` (default) ranks files; `symbol` ranks the functions, methods and accessors of the
    /// files the window touched. The two modes answer different row shapes.
    #[serde(default)]
    pub granularity: Option<String>,
    /// What ranks the rows: `commits` (the default) or `lines`, the lines the window's commits
    /// added and removed. File rows only.
    #[serde(default)]
    pub sort: Option<String>,
    /// A mailmap file, repo-relative, folding the emails one person committed under onto the email
    /// that person is known by in `ownership` and `authors`. File rows only. Absent, every commit
    /// email stands alone.
    #[serde(default)]
    pub mailmap: Option<RelPath>,
}

/// The smallest value in each signal's top slice; absent when no file has the signal.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HotspotThresholds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authors: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbols: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest_function: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importers: Option<u32>,
}

/// Who has changed a file in the window, by share of its commits.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Ownership {
    /// The author with the most commits to the file (the lowercased email, or the name when a
    /// commit has none); the alphabetically first on a tie.
    pub top_author: String,
    /// The top author's share of the file's commits in the window, a whole percentage.
    pub top_share: u32,
    /// The fewest authors whose commits together make up at least 80% of the file's commits.
    pub bus_factor: u32,
}

/// One file where two or more signals are in their top slice. Every number is raw; there is no score.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct HotspotRow {
    pub path: RelPath,
    /// The signals whose top slice holds this file, in [`HotspotThresholds`] order.
    pub signals: Vec<String>,
    /// Commits in the window that touched the file.
    pub commits: u32,
    /// Lines the window's commits added to the file plus lines they removed, counted against a
    /// commit's first parent; a binary file, a file over the diff size ceiling and a repository's
    /// first commit count zero. A file moved inside the window counts its earlier commits here.
    pub lines_changed: u32,
    /// Distinct author emails (the name when a commit has none) among those commits.
    pub authors: u32,
    pub lines: u32,
    pub symbols: u32,
    /// Lines of the longest function or method (0 when it has none); `null` when the file changed
    /// since the scan.
    pub longest_function: Option<u32>,
    /// `name:line` of that function.
    pub longest_function_at: Option<String>,
    /// Files importing this one (runtime imports); `null` when no resolver reads its language.
    pub importers: Option<u32>,
    /// Author shares of the commits counted in `commits`.
    pub ownership: Ownership,
}

/// The smallest value of each symbol factor in its top slice; absent when no symbol has the factor.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct SymbolThresholds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authors: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nesting: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cyclomatic: Option<u32>,
}

/// One function-like symbol where two or more factors are in their top slice. Every number is raw;
/// there is no score. `commits` and `authors` count the window's commits, the rest read the
/// indexed outline.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct SymbolHotspotRow {
    pub path: RelPath,
    pub name: String,
    pub kind: String,
    /// 1-based first line of the definition.
    pub line: u32,
    /// 1-based last line of the definition, inclusive.
    pub end_line: u32,
    /// The factors whose top slice holds this symbol, in [`SymbolThresholds`] order.
    pub signals: Vec<String>,
    /// Commits in the window whose content changed the symbol's body, its introduction included;
    /// compared by the normalized fingerprint `git log --symbol` uses.
    pub commits: u32,
    /// Distinct authors among those commits.
    pub authors: u32,
    /// Rows the definition spans.
    pub lines: u32,
    /// Entries in its parameter list.
    pub params: u32,
    /// Deepest nesting of branches, loops, `match` and `try` in its body.
    pub max_nesting: u32,
    /// One plus the branches, loops, cases, handlers and short-circuit operators in its body.
    pub cyclomatic: u32,
    /// Where each factor sits among the symbols ranked: the share of the other symbols with a lower
    /// value, a whole percentage. The largest value is 100 unless it is tied, and a value every
    /// symbol shares is 0.
    pub percentiles: SymbolPercentiles,
}

/// The percentile rank of each factor of one symbol.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct SymbolPercentiles {
    pub commits: u32,
    pub authors: u32,
    pub lines: u32,
    pub params: u32,
    pub max_nesting: u32,
    pub cyclomatic: u32,
}

/// The answer of `basemind git hotspots`.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct HotspotsResponse {
    /// The window length as asked (`90d`).
    pub since: String,
    /// Unix seconds: the window is `[window_start, window_end]`, ending at HEAD's commit time, or where `until` or `rev` put it.
    pub window_start: i64,
    pub window_end: i64,
    /// Commits in the window.
    pub commits: u32,
    /// The population ranked: indexed files in scope that a commit in the window touched, or, with
    /// `granularity: symbol`, their function-like symbols.
    pub files_considered: u32,
    /// The top slice of each signal, as a percentage of `files_considered`.
    pub slice_percent: u32,
    /// The top slice of each file signal; empty with `granularity: symbol`.
    pub thresholds: HotspotThresholds,
    /// Files (or, with `granularity: symbol`, symbols) with two or more signals in their top
    /// slice, before `limit`.
    pub total: u32,
    /// File rows; empty with `granularity: symbol`.
    pub files: Vec<HotspotRow>,
    /// Symbol rows, with `granularity: symbol`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<SymbolHotspotRow>,
    /// The top slice of each symbol factor, with `granularity: symbol`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_thresholds: Option<SymbolThresholds>,
    /// Set when the commit walk stopped before the window's start, or (with `granularity: symbol`)
    /// when a file's symbol walk was capped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// Signals that were not measured everywhere, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// True when the git-history index could not answer for HEAD and the window was walked live:
    /// slower, and counting nothing beyond the live walk's cap. The counts are still real.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    pub elapsed_us: u64,
}
