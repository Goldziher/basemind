//! `basemind git cochange` (#586, ADR-0047): the files that change in the same commits as one file.
//!
//! Coupling is counted over the commits of a window (the same walk as `git hotspots`): `support` is
//! the commits touching both files, `confidence` that over the target's commits, `lift` that over
//! what independent change rates would share. A commit touching more than `max_files` files is
//! skipped, since a merge, a reformat or a mass rename couples everything. Files with the
//! `generated` or `vendored` role are left out unless asked for. This is co-change, not
//! dependency: the import graph answers the latter.

use ahash::{AHashMap, AHashSet};

use super::hotspots::{Window, parse_since, window_of};
use crate::config::{PathRoles, Role};
use crate::engine::error::EngineError;
use crate::engine::timing::elapsed_us;
use crate::engine::types::git::{CochangeParams, CochangeResponse, CochangeRow};
use crate::engine::workspace::Workspace;
use crate::git::FileStat;
use crate::path::RelPath;

const SINCE_DEFAULT: &str = "90d";
const MIN_SUPPORT_DEFAULT: u32 = 2;
const LIMIT_DEFAULT: u32 = 20;
const LIMIT_MAX: u32 = 200;
const MAX_FILES_DEFAULT: u32 = 50;
/// Roles a row is dropped for unless the caller names them in `include_roles`.
const EXCLUDED_ROLES: [Role; 2] = [Role::Generated, Role::Vendored];
/// Decimal places of `confidence` and `lift`.
const RATIO_SCALE: f64 = 10_000.0;

impl Workspace {
    /// `basemind git cochange`: the files that changed in the same commits as `p.path`, by support.
    pub fn git_cochange(&self, p: CochangeParams) -> Result<CochangeResponse, EngineError> {
        let started = std::time::Instant::now();
        let since = p.since.unwrap_or_else(|| SINCE_DEFAULT.to_string());
        let span = parse_since(&since)?;
        let min_support = at_least_one("min_support", p.min_support, MIN_SUPPORT_DEFAULT)?;
        let max_files = at_least_one("max_files", p.max_files, MAX_FILES_DEFAULT)? as usize;
        let limit = at_least_one("limit", p.limit, LIMIT_DEFAULT)?.min(LIMIT_MAX) as usize;
        let excluded = excluded_roles(p.include_roles.as_deref().unwrap_or_default())?;
        let roles = PathRoles::from_scan(&self.config.scan);

        let window = window_of(self, span, true)?;
        let target = window.renamed_to.get(&p.path).unwrap_or(&p.path);
        let tally = tally(&window.commit_files, target, max_files);
        let mut files = tally.rows(min_support, |path| {
            let Some(path) = path.as_str() else { return true };
            !roles.roles_of(path).iter().any(|role| excluded.contains(role))
        });
        let total = files.len() as u32;
        files.truncate(limit);
        let mut notes = Vec::new();
        if !window.renames_followed {
            notes.push(
                "renames are not followed: the git-history index does not answer for HEAD yet, so a file moved in the window counts under each of its paths"
                    .to_string(),
            );
        }
        if tally.target_commits == 0 {
            notes.push(format!(
                "no commit in the window touched `{}`: widen `since` or check the path",
                p.path
            ));
        }
        Ok(CochangeResponse {
            path: p.path,
            since,
            window_start: window.start,
            window_end: window.end,
            commits_considered: tally.considered,
            commits_skipped: tally.skipped,
            target_commits: tally.target_commits,
            total,
            files,
            truncated: window.truncated_reason.is_some(),
            truncated_reason: (window.truncated_reason).map(str::to_string),
            notes,
            elapsed_us: elapsed_us(started),
        })
    }
}

/// The files that changed in a commit with one of `targets` over the 90-day co-change window, read
/// from the git-history index alone. `None` when the index cannot answer for HEAD (no repository, no
/// index, or an index that has not caught up), so a caller does not claim history it does not have.
/// A file renamed in the window counts under the path its commits wrote, not its newest one.
pub(crate) fn co_changed_with(ws: &Workspace, targets: &[RelPath]) -> Option<AHashSet<RelPath>> {
    let repo = ws.repo.as_deref()?;
    let head = super::common::head_sha(repo).ok()?;
    let end = repo.commit_time(&head)?;
    let span = parse_since(SINCE_DEFAULT).ok()?;
    // Renames are not followed: the window is read for one answer, not to name each file by its
    // newest path, and a rename read per commit is the expensive half of a window.
    let window = super::hotspots::indexed_window(ws, &head, end, span, true, false, false)?;
    Some(shared_with(&window.commit_files, targets))
}

/// The files that changed in a commit that also touched one of `targets`.
fn shared_with(commits: &[(i64, Vec<RelPath>)], targets: &[RelPath]) -> AHashSet<RelPath> {
    let targets: AHashSet<&RelPath> = targets.iter().collect();
    let mut shared = AHashSet::new();
    for (_, files) in commits {
        if files.iter().any(|file| targets.contains(file)) {
            shared.extend(files.iter().filter(|file| !targets.contains(file)).cloned());
        }
    }
    shared
}

impl Window {
    /// Name every file by the newest path it had in the window. `stats_of` gives a commit's file
    /// statistics by sha; one that moved a file names its old path, and the commits before it that
    /// list the old path list the new one. A move's source, listed as a removal, is left out.
    pub(super) fn follow_renames(&mut self, stats_of: impl Fn(&str) -> Vec<FileStat>) {
        for ((_, files), sha) in self.commit_files.iter_mut().zip(&self.commit_shas) {
            let stats = stats_of(sha);
            let changed: AHashSet<&RelPath> = stats.iter().map(|stat| &stat.path).collect();
            let sources: AHashSet<&RelPath> = stats.iter().filter_map(|stat| stat.renamed_from.as_ref()).collect();
            let mut named: Vec<RelPath> = files
                .drain(..)
                .filter(|path| !sources.contains(path) || changed.contains(path))
                .map(|path| self.renamed_to.get(&path).cloned().unwrap_or(path))
                .collect();
            named.sort_unstable();
            named.dedup();
            *files = named;
            for stat in &stats {
                if let Some(from) = &stat.renamed_from {
                    let newest = self.renamed_to.get(&stat.path).unwrap_or(&stat.path).clone();
                    self.renamed_to.insert(from.clone(), newest);
                }
            }
        }
        self.renames_followed = true;
    }
}

/// `value`, or `default` when absent; zero is refused.
fn at_least_one(name: &str, value: Option<u32>, default: u32) -> Result<u32, EngineError> {
    match value {
        Some(0) => Err(EngineError::invalid_argument(format!(
            "`git_cochange`: `{name}` must be at least 1; omit it for the default of {default}."
        ))),
        Some(value) => Ok(value),
        None => Ok(default),
    }
}

/// The roles to drop: [`EXCLUDED_ROLES`] less the ones `include_roles` names.
fn excluded_roles(include_roles: &[String]) -> Result<Vec<Role>, EngineError> {
    let mut excluded = EXCLUDED_ROLES.to_vec();
    for name in include_roles {
        let role = Role::ALL.into_iter().find(|role| role.as_str() == name).ok_or_else(|| {
            EngineError::invalid_argument(format!(
                "`git_cochange`: unknown role `{name}` in `include_roles`; the roles are test, infra, generated, vendored and example."
            ))
        })?;
        excluded.retain(|excluded| *excluded != role);
    }
    Ok(excluded)
}

/// Commit counts over the window's commits that were not skipped for their size.
struct Tally {
    considered: u32,
    skipped: u32,
    target_commits: u32,
    /// Per file, the commits that touched it.
    commits: AHashMap<RelPath, u32>,
    /// Per file other than the target, the commits shared with it and the newest one's time.
    shared: AHashMap<RelPath, (u32, i64)>,
}

/// Count `commits` (author time and files each) for `target`, skipping those over `max_files`.
fn tally(commits: &[(i64, Vec<RelPath>)], target: &RelPath, max_files: usize) -> Tally {
    let mut tally = Tally {
        considered: 0,
        skipped: 0,
        target_commits: 0,
        commits: AHashMap::new(),
        shared: AHashMap::new(),
    };
    for (time, files) in commits {
        if files.len() > max_files {
            tally.skipped += 1;
            continue;
        }
        tally.considered += 1;
        for file in files {
            *tally.commits.entry(file.clone()).or_default() += 1;
        }
        if !files.contains(target) {
            continue;
        }
        tally.target_commits += 1;
        for file in files.iter().filter(|file| *file != target) {
            let (support, last_seen) = tally.shared.entry(file.clone()).or_insert((0, i64::MIN));
            *support += 1;
            *last_seen = (*last_seen).max(*time);
        }
    }
    tally
}

impl Tally {
    /// The files sharing at least `min_support` commits with the target that `keep` admits, most
    /// support first, then confidence, lift and path.
    fn rows(&self, min_support: u32, keep: impl Fn(&RelPath) -> bool) -> Vec<CochangeRow> {
        let considered = f64::from(self.considered);
        let target = f64::from(self.target_commits);
        let mut rows: Vec<CochangeRow> = self
            .shared
            .iter()
            .filter(|(path, (support, _))| *support >= min_support && keep(path))
            .map(|(path, (support, last_seen))| {
                let support_f = f64::from(*support);
                let other = f64::from(self.commits[path]);
                CochangeRow {
                    path: path.clone(),
                    support: *support,
                    confidence: round(support_f / target),
                    lift: round(support_f * considered / (target * other)),
                    last_seen: *last_seen,
                }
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

fn round(value: f64) -> f64 {
    (value * RATIO_SCALE).round() / RATIO_SCALE
}

#[cfg(test)]
#[path = "cochange_tests.rs"]
mod tests;
