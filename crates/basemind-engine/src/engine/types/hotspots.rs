//! Types of `basemind git hotspots` (CLI-only, ADR-0047).

use serde::{Deserialize, Serialize};

use crate::path::RelPath;

/// Arguments of `basemind git hotspots` (CLI-only, ADR-0047).
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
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
}

/// The smallest value in each signal's top slice; absent when no file has the signal.
#[derive(Debug, Default, Serialize)]
pub struct HotspotThresholds {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authors: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbols: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longest_function: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub importers: Option<u32>,
}

/// Who has changed a file in the window, by share of its commits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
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
#[derive(Debug, Serialize)]
pub struct HotspotRow {
    pub path: RelPath,
    /// The signals whose top slice holds this file, in [`HotspotThresholds`] order.
    pub signals: Vec<&'static str>,
    /// Commits in the window that touched the file.
    pub commits: u32,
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

/// The answer of `basemind git hotspots`.
#[derive(Debug, Serialize)]
pub struct HotspotsResponse {
    /// The window length as asked (`90d`).
    pub since: String,
    /// Unix seconds: the window is `[window_start, window_end]`, ending at HEAD's commit time, or where `until` or `rev` put it.
    pub window_start: i64,
    pub window_end: i64,
    /// Commits in the window.
    pub commits: u32,
    /// Indexed files in scope that a commit in the window touched: the population ranked.
    pub files_considered: u32,
    /// The top slice of each signal, as a percentage of `files_considered`.
    pub slice_percent: u32,
    pub thresholds: HotspotThresholds,
    /// Files with two or more signals in their top slice, before `limit`.
    pub total: u32,
    pub files: Vec<HotspotRow>,
    /// Set when the commit walk stopped before the window's start.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<&'static str>,
    /// Signals that were not measured everywhere, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub elapsed_us: u64,
}
