//! Types of `basemind git cochange` (CLI-only, ADR-0047).

use serde::{Deserialize, Serialize};

use crate::path::RelPath;

/// Arguments of `basemind git cochange` (CLI-only, ADR-0047).
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CochangeParams {
    /// The file whose co-changing files are listed.
    pub path: RelPath,
    /// Window ending at HEAD's commit time: `<N>d`, `<N>w` or `<N>y`; default `90d`.
    #[serde(default)]
    pub since: Option<String>,
    /// Fewest commits a file must share with `path` to be listed; default 2.
    #[serde(default)]
    pub min_support: Option<u32>,
    /// Commits touching more files than this are skipped (merges, reformats, mass renames);
    /// default 50.
    #[serde(default)]
    pub max_commit_files: Option<u32>,
    /// List files with the `generated` or `vendored` role too; default false.
    #[serde(default)]
    pub include_generated: bool,
    /// Rows returned; default 20, at most 200.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// One file that changed in the same commits as the target. Every number is a count over commits.
#[derive(Debug, Serialize)]
pub struct CochangeRow {
    pub path: RelPath,
    /// Commits that touched both this file and the target.
    pub support: u32,
    /// `support` over the commits that touched the target.
    pub confidence: f64,
    /// `confidence` over the share of considered commits that touched this file: above 1 the pair
    /// changes together more often than chance, 1 is chance.
    pub lift: f64,
    /// Unix seconds of the newest shared commit's author time.
    pub last_seen: i64,
}

/// The answer of `basemind git cochange`.
#[derive(Debug, Serialize)]
pub struct CochangeResponse {
    /// The file asked about.
    pub path: RelPath,
    /// The window as asked (`90d`).
    pub since: String,
    /// Unix seconds: the window is `[window_start, window_end]`, ending at HEAD's commit time.
    pub window_start: i64,
    pub window_end: i64,
    /// Commits in the window that were counted: those touching at most `max_commit_files` files.
    pub commits_considered: u32,
    /// Commits in the window skipped for touching more than `max_commit_files` files.
    pub commits_skipped: u32,
    /// Counted commits that touched the target.
    pub target_commits: u32,
    /// Files sharing at least `min_support` commits with the target, before `limit`.
    pub total: u32,
    pub files: Vec<CochangeRow>,
    /// Set when the commit walk stopped before the window's start.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<&'static str>,
    pub elapsed_us: u64,
}
