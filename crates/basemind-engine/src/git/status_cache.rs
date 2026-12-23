//! The working-tree status of one worktree, kept between calls.
//!
//! A status is one `lstat` per index entry plus the untracked walk: seconds on a large checkout,
//! and agents ask for it repeatedly within moments (every `changed`-scoped call, every `git_diff`
//! status). A computed status is kept until something that can change it happens: the index file
//! changes (size or mtime), `HEAD` moves, the file watcher saw a batch of edits
//! ([`StatusCache::invalidate`]), or the age bound passes.
//!
//! The age bound covers edits the watcher filters out (excluded or non-indexable paths), which
//! still change a status. It is [`MAX_AGE`] (5 s) for a host without a watcher that can be relied
//! on, and [`MAX_AGE_WATCHED`] (60 s) while a watcher reports edits ([`WatchHealth::reports_edits`]):
//! then every edit it does not filter out has already dropped the entry, so the bound only has to
//! cover the filtered ones, and a status asked for every half minute is no longer recomputed at
//! each call. Whether the watcher can be relied on is part of the [`Stamp`], so an entry computed
//! before the watcher was armed, or while it was degraded, is never served on the long bound.

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use super::{GitError, WorkingTreeStatus};
use crate::watch_health::WatchHealth;

/// The longest a status is served without recomputing, whatever else is unchanged, when no watcher
/// reports edits.
const MAX_AGE: Duration = Duration::from_secs(5);

/// The same bound while a watcher reports edits: what is left to cover is an edit to a path the
/// watcher filters out (excluded, or not indexable), which `git status` still lists. A minute is
/// long enough to span the interval of an agent that polls the status, and short enough that such
/// an edit shows up within a poll or two.
const MAX_AGE_WATCHED: Duration = Duration::from_secs(60);

/// How untracked files are listed: the two statuses [`super::Repo`] offers, kept apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Listing {
    /// As `status.showUntrackedFiles` says (directories may collapse).
    Porcelain,
    /// Every untracked file on its own.
    PerFile,
}

impl Listing {
    fn slot(self) -> usize {
        match self {
            Listing::Porcelain => 0,
            Listing::PerFile => 1,
        }
    }
}

/// What a cached status was computed against; any difference makes it stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stamp {
    /// The index file's mtime and size, `None` when it cannot be read (no index yet).
    index: Option<(SystemTime, u64)>,
    head: Option<gix::ObjectId>,
    generation: u64,
    /// Whether a watcher reported edits when the status was computed.
    watched: bool,
}

impl Stamp {
    /// The stamp of `local`'s worktree now, at watcher generation `generation`, `watched` telling
    /// whether a watcher reports edits.
    pub(super) fn read(local: &gix::Repository, generation: u64, watched: bool) -> Self {
        let index = fs::metadata(local.git_dir().join("index"))
            .ok()
            .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
        Self {
            index,
            head: local.head_id().ok().map(gix::Id::detach),
            generation,
            watched,
        }
    }

    /// How long a status computed against this stamp may be served.
    fn max_age(&self) -> Duration {
        if self.watched { MAX_AGE_WATCHED } else { MAX_AGE }
    }
}

/// Whether a status stamped `cached`, computed `age` ago, still answers a call stamped `now`.
fn is_valid(cached: &Stamp, now: &Stamp, age: Duration) -> bool {
    cached == now && age < now.max_age()
}

struct Entry {
    stamp: Stamp,
    computed: Instant,
    status: WorkingTreeStatus,
}

/// The cached statuses of one worktree, one per [`Listing`].
#[derive(Default)]
pub(super) struct StatusCache {
    slots: Mutex<[Option<Entry>; 2]>,
    generation: AtomicU64,
    computations: AtomicU64,
    /// The watcher that keeps this cache honest, once the host runs one.
    watch: Mutex<Option<Arc<WatchHealth>>>,
}

impl StatusCache {
    /// Drops every cached status: the watcher saw edits the index and `HEAD` do not show.
    pub(super) fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Lets the cache lean on `health`'s watcher: while it [reports edits](WatchHealth::reports_edits)
    /// a status is kept for [`MAX_AGE_WATCHED`].
    pub(super) fn watch(&self, health: Arc<WatchHealth>) {
        *self.watch.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(health);
        self.invalidate();
    }

    fn watched(&self) -> bool {
        self.watch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|health| health.reports_edits())
    }

    /// How many statuses were computed rather than served from the cache.
    pub(super) fn computations(&self) -> u64 {
        self.computations.load(Ordering::Acquire)
    }

    /// The cached status for `listing` when it is still valid, else `compute`'s, which is then
    /// kept. The lock is held while computing, so concurrent callers share one computation.
    ///
    /// The stamp is read before `compute` runs, so an edit during the computation leaves the entry
    /// stamped older than the state it may reflect and the next call recomputes.
    pub(super) fn get_or_compute(
        &self,
        local: &gix::Repository,
        listing: Listing,
        compute: impl FnOnce() -> Result<WorkingTreeStatus, GitError>,
    ) -> Result<WorkingTreeStatus, GitError> {
        let mut slots = self.slots.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let stamp = Stamp::read(local, self.generation.load(Ordering::Acquire), self.watched());
        let slot = &mut slots[listing.slot()];
        if let Some(entry) = slot.as_ref()
            && is_valid(&entry.stamp, &stamp, entry.computed.elapsed())
        {
            return Ok(entry.status.clone());
        }
        let status = compute()?;
        self.computations.fetch_add(1, Ordering::AcqRel);
        *slot = Some(Entry {
            stamp,
            computed: Instant::now(),
            status: status.clone(),
        });
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(generation: u64, watched: bool) -> Stamp {
        Stamp {
            index: None,
            head: None,
            generation,
            watched,
        }
    }

    #[test]
    fn an_unwatched_status_is_served_for_the_short_bound_only() {
        let at = stamp(1, false);
        assert!(is_valid(&at, &at, MAX_AGE - Duration::from_millis(1)));
        assert!(!is_valid(&at, &at, MAX_AGE));
    }

    #[test]
    fn a_watched_status_is_served_for_the_long_bound() {
        let at = stamp(1, true);
        assert!(is_valid(&at, &at, MAX_AGE * 2));
        assert!(is_valid(&at, &at, MAX_AGE_WATCHED - Duration::from_millis(1)));
        assert!(!is_valid(&at, &at, MAX_AGE_WATCHED));
    }

    #[test]
    fn a_watcher_edit_drops_the_status_at_any_age() {
        assert!(!is_valid(&stamp(1, true), &stamp(2, true), Duration::ZERO));
    }

    /// A status computed before the watcher was armed, or while it was degraded, was not watched:
    /// it is not served just because the watcher is sound now.
    #[test]
    fn a_status_computed_unwatched_is_not_served_once_watched() {
        assert!(!is_valid(&stamp(1, false), &stamp(1, true), Duration::ZERO));
    }

    /// A watcher that degrades drops the status even when nothing else moved.
    #[test]
    fn a_watcher_that_degrades_drops_the_status() {
        assert!(!is_valid(&stamp(1, true), &stamp(1, false), Duration::ZERO));
    }

    #[test]
    fn the_cache_leans_on_a_watcher_only_while_it_reports_edits() {
        let cache = StatusCache::default();
        assert!(!cache.watched(), "no watcher attached");
        let health = Arc::new(WatchHealth::default());
        cache.watch(Arc::clone(&health));
        assert!(!cache.watched(), "attached but not armed");
        health.begin();
        health.arm();
        assert!(cache.watched());
        health.clear();
        assert!(!cache.watched(), "the watcher exited");
    }

    #[test]
    fn attaching_a_watcher_drops_a_status_computed_before() {
        let cache = StatusCache::default();
        let before = cache.generation.load(Ordering::Acquire);
        cache.watch(Arc::new(WatchHealth::default()));
        assert_ne!(before, cache.generation.load(Ordering::Acquire));
    }

    fn init_repo(root: &std::path::Path) -> gix::Repository {
        let output = crate::testing::git_command()
            .current_dir(root)
            .args(["init", "-q"])
            .output()
            .expect("git init");
        assert!(output.status.success(), "{output:?}");
        gix::open(root).expect("open")
    }

    /// Concurrent callers of one listing share one computation instead of each walking the tree.
    #[test]
    fn concurrent_callers_share_one_computation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = init_repo(dir.path()).into_sync();
        let cache = StatusCache::default();
        let ran = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let local = shared.to_thread_local();
                    cache
                        .get_or_compute(&local, Listing::Porcelain, || {
                            ran.fetch_add(1, Ordering::AcqRel);
                            std::thread::sleep(Duration::from_millis(100));
                            Ok(WorkingTreeStatus::default())
                        })
                        .expect("status");
                });
            }
        });
        assert_eq!(ran.load(Ordering::Acquire), 1);
        assert_eq!(cache.computations(), 1);
    }

    /// A watcher edit forces a recomputation even within the bound.
    #[test]
    fn an_invalidated_status_is_recomputed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let local = init_repo(dir.path());
        let cache = StatusCache::default();
        let compute = || Ok(WorkingTreeStatus::default());
        cache
            .get_or_compute(&local, Listing::Porcelain, compute)
            .expect("first");
        cache
            .get_or_compute(&local, Listing::Porcelain, compute)
            .expect("second");
        assert_eq!(cache.computations(), 1);
        cache.invalidate();
        cache
            .get_or_compute(&local, Listing::Porcelain, compute)
            .expect("third");
        assert_eq!(cache.computations(), 2);
    }
}
