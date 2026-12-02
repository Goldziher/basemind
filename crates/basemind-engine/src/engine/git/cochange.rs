//! `basemind git cochange` (#586, ADR-0047): the files that change in the same commits as one file.
//!
//! Temporal coupling, not dependency: two files are coupled when commits touch both, whether or not
//! one imports the other. Every number is a count over the commits of a window: `support` is the
//! commits that touched both files, `confidence` that over the target's commits, `lift` that against
//! how often the other file changes at all. A commit touching more than `max_commit_files` files
//! (a merge, a reformat, a mass rename) says nothing about coupling and is skipped. Files with the
//! `generated` or `vendored` role are left out unless asked for. File level only; renames are not
//! followed.

use ahash::AHashMap;

use super::hotspots::{SINCE_DEFAULT, parse_window, walk_history};
use crate::config::{PathRoles, Role};
use crate::engine::error::EngineError;
use crate::engine::timing::elapsed_us;
use crate::engine::types::git::{CochangeParams, CochangeResponse, CochangeRow};
use crate::engine::workspace::Workspace;
use crate::git::CommitInfo;
use crate::path::RelPath;

const COMMAND: &str = "git_cochange";
const LIMIT_DEFAULT: u32 = 20;
const LIMIT_MAX: u32 = 200;
const MIN_SUPPORT_DEFAULT: u32 = 2;
const MAX_COMMIT_FILES_DEFAULT: u32 = 50;
/// Ratios are reported to this many decimal places, so a float's last bits never reach the output.
const RATIO_SCALE: f64 = 10_000.0;

impl Workspace {
    /// `basemind git cochange`: the files that changed in the same commits as `path` over a window.
    pub fn git_cochange(&self, p: CochangeParams) -> Result<CochangeResponse, EngineError> {
        let started = std::time::Instant::now();
        let options = Options::parse(&p)?;
        let span = parse_window(COMMAND, &options.since)?;
        let mut tally = Tally::new(p.path.clone(), options.max_commit_files);
        let bounds = walk_history(self, span, |commit| tally.add(commit))?;

        let roles = PathRoles::from_scan(&self.config.scan);
        let mut rows = tally.rows(options.min_support, |path| {
            options.include_generated || !is_generated_or_vendored(&roles, path)
        });
        let total = rows.len() as u32;
        rows.truncate(options.limit);
        Ok(CochangeResponse {
            path: p.path,
            since: options.since,
            window_start: bounds.start,
            window_end: bounds.end,
            commits_considered: tally.considered,
            commits_skipped: tally.skipped,
            target_commits: tally.target_commits,
            total,
            files: rows,
            truncated: bounds.truncated_reason.is_some(),
            truncated_reason: bounds.truncated_reason,
            elapsed_us: elapsed_us(started),
        })
    }
}

/// The arguments with their defaults applied and their bounds checked.
struct Options {
    since: String,
    min_support: u32,
    max_commit_files: u32,
    include_generated: bool,
    limit: usize,
}

impl Options {
    fn parse(p: &CochangeParams) -> Result<Self, EngineError> {
        if p.path.as_bytes().is_empty() {
            return Err(EngineError::invalid_argument(format!(
                "`{COMMAND}`: `path` must name a file"
            )));
        }
        let at_least_one = |name: &str, value: Option<u32>, default: u32| match value {
            Some(0) => Err(EngineError::invalid_argument(format!(
                "`{COMMAND}`: `{name}` must be at least 1; omit it for the default of {default}."
            ))),
            Some(value) => Ok(value),
            None => Ok(default),
        };
        Ok(Self {
            since: p.since.clone().unwrap_or_else(|| SINCE_DEFAULT.to_string()),
            min_support: at_least_one("min_support", p.min_support, MIN_SUPPORT_DEFAULT)?,
            max_commit_files: at_least_one("max_commit_files", p.max_commit_files, MAX_COMMIT_FILES_DEFAULT)?,
            include_generated: p.include_generated,
            limit: at_least_one("limit", p.limit, LIMIT_DEFAULT)?.min(LIMIT_MAX) as usize,
        })
    }
}

fn is_generated_or_vendored(roles: &PathRoles, path: &RelPath) -> bool {
    path.as_str()
        .is_some_and(|path| roles.has(path, Role::Generated) || roles.has(path, Role::Vendored))
}

/// What the counted commits of a window say about each file.
#[derive(Default)]
struct PathCount {
    /// Counted commits that touched the file.
    commits: u32,
    /// Of those, the commits that also touched the target.
    together: u32,
    /// Author time of the newest of the commits shared with the target.
    last_seen: i64,
}

/// The counts of one walk.
struct Tally {
    target: RelPath,
    max_commit_files: usize,
    considered: u32,
    skipped: u32,
    target_commits: u32,
    per_path: AHashMap<RelPath, PathCount>,
}

impl Tally {
    fn new(target: RelPath, max_commit_files: u32) -> Self {
        Self {
            target,
            max_commit_files: max_commit_files as usize,
            considered: 0,
            skipped: 0,
            target_commits: 0,
            per_path: AHashMap::new(),
        }
    }

    fn add(&mut self, commit: CommitInfo) {
        if commit.files.len() > self.max_commit_files {
            self.skipped += 1;
            return;
        }
        self.considered += 1;
        let with_target = commit.files.iter().any(|(path, _)| *path == self.target);
        if with_target {
            self.target_commits += 1;
        }
        for (path, _) in commit.files {
            let shared = with_target && path != self.target;
            let count = self.per_path.entry(path).or_default();
            count.commits += 1;
            if shared {
                count.together += 1;
                count.last_seen = count.last_seen.max(commit.author_time_unix);
            }
        }
    }

    /// The files sharing at least `min_support` commits with the target that `keep` accepts,
    /// most-shared first, then by lift, then by path.
    fn rows(&self, min_support: u32, keep: impl Fn(&RelPath) -> bool) -> Vec<CochangeRow> {
        let mut rows: Vec<CochangeRow> = self
            .per_path
            .iter()
            .filter(|(path, count)| **path != self.target && count.together >= min_support && keep(path))
            .map(|(path, count)| CochangeRow {
                path: path.clone(),
                support: count.together,
                confidence: ratio(f64::from(count.together), f64::from(self.target_commits)),
                lift: ratio(
                    f64::from(count.together) * f64::from(self.considered),
                    f64::from(self.target_commits) * f64::from(count.commits),
                ),
                last_seen: count.last_seen,
            })
            .collect();
        rows.sort_by(|a, b| {
            b.support
                .cmp(&a.support)
                .then(b.lift.total_cmp(&a.lift))
                .then_with(|| a.path.cmp(&b.path))
        });
        rows
    }
}

/// `numerator / denominator` to four decimals; 0 when the denominator is.
fn ratio(numerator: f64, denominator: f64) -> f64 {
    if denominator == 0.0 {
        return 0.0;
    }
    (numerator / denominator * RATIO_SCALE).round() / RATIO_SCALE
}

#[cfg(test)]
#[path = "cochange_tests.rs"]
mod tests;
