//! How far `HEAD` has moved from a commit: the staleness an external index is judged by (issue #1011).

use super::Repo;

impl Repo {
    /// How many commits `HEAD` has that `commit` does not: `0` for `HEAD` itself, `n` when `commit` is
    /// `n` commits back on its history. `None` when `commit` does not name a commit here (a sha from
    /// a clone that was never fetched), or `HEAD` is unborn. A commit on another branch counts the
    /// commits of `HEAD` it lacks.
    pub fn commits_since(&self, commit: &str) -> Option<u32> {
        let local = self.local();
        let head = local.head_id().ok()?.detach();
        let base = local.rev_parse_single(commit).ok()?.detach();
        local.find_commit(base).ok()?;
        let mut walk = local.rev_walk([head]).with_hidden([base]).all().ok()?;
        let count = walk.try_fold(0u32, |count, step| step.ok().map(|_| count.saturating_add(1)))?;
        Some(count)
    }
}

#[cfg(test)]
#[path = "distance_tests.rs"]
mod tests;
