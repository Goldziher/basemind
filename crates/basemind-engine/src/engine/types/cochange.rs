//! Types of `basemind git cochange` (CLI-only, ADR-0047).

use serde::{Deserialize, Serialize};

use crate::path::RelPath;

/// Arguments of `basemind git cochange` (CLI-only, ADR-0047).
#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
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
    /// Rows returned; default 20, at most 200.
    #[serde(default)]
    pub limit: Option<u32>,
    /// A commit touching more files than this is skipped (merges, reformats, mass renames);
    /// default 50.
    #[serde(default)]
    pub max_files: Option<u32>,
    /// Roles to list although they are excluded by default: `generated`, `vendored`.
    #[serde(default)]
    pub include_roles: Option<Vec<String>>,
}

/// One file that changed in the same commits as the target.
#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
pub struct CochangeRow {
    pub path: RelPath,
    /// Commits that touched both this file and the target.
    pub support: u32,
    /// `support` over the commits that touched the target.
    pub confidence: f64,
    /// `support` over what independent changes would share: above 1 the two change together more
    /// than their own change rates predict.
    pub lift: f64,
    /// Unix seconds: the newest commit that touched both.
    pub last_seen: i64,
}

/// The answer of `basemind git cochange`. Coupling is a count of commits, not a dependency: two
/// files can change together with no import between them, and an import need not change together.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct CochangeResponse {
    pub path: RelPath,
    /// The window as asked (`90d`).
    pub since: String,
    /// Unix seconds: the window is `[window_start, window_end]`, ending at HEAD's commit time.
    pub window_start: i64,
    pub window_end: i64,
    /// Commits the counts are taken over: the window's commits not skipped for their size.
    pub commits_considered: u32,
    /// Commits in the window skipped for touching more than `max_files` files.
    pub commits_skipped: u32,
    /// Considered commits that touched the target.
    pub target_commits: u32,
    /// Files meeting `min_support`, before `limit`.
    pub total: u32,
    pub files: Vec<CochangeRow>,
    /// Set when the commit walk stopped before the window's start.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub elapsed_us: u64,
}
