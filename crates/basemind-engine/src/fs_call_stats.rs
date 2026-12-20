//! Process-wide counts of the filesystem calls the scan's per-file path makes, so a profile-free
//! run can say how many calls an unchanged file costs (issues #594, #596).
//!
//! Each counter is a relaxed atomic bumped next to the call it names. The scan resets them when its
//! extract phase starts and logs a [`FsCallSnapshot`] at debug level when it ends. Concurrent scans
//! in one process share the counters, so a figure is exact only for a single scan.

use std::sync::atomic::{AtomicU64, Ordering};

/// Which per-file filesystem call a [`note`] counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsCall {
    /// The `stat` of a source file by the unchanged-file check.
    UnchangedStat,
    /// A blob-presence check the in-memory listing could not answer, so it hit the filesystem.
    PresenceProbe,
    /// A blob directory listed into the presence set.
    PresenceListing,
    /// A blob created in place with `create_new`.
    BlobCreate,
    /// A tmp-file rename publishing a blob or sidecar.
    BlobRename,
}

/// One set of call counters. The process keeps one ([`COUNTERS`]); a test builds its own.
#[derive(Debug, Default)]
pub(crate) struct FsCounters {
    unchanged_stats: AtomicU64,
    presence_probes: AtomicU64,
    presence_listings: AtomicU64,
    blob_creates: AtomicU64,
    blob_renames: AtomicU64,
}

impl FsCounters {
    const fn new() -> Self {
        Self {
            unchanged_stats: AtomicU64::new(0),
            presence_probes: AtomicU64::new(0),
            presence_listings: AtomicU64::new(0),
            blob_creates: AtomicU64::new(0),
            blob_renames: AtomicU64::new(0),
        }
    }

    fn counter(&self, call: FsCall) -> &AtomicU64 {
        match call {
            FsCall::UnchangedStat => &self.unchanged_stats,
            FsCall::PresenceProbe => &self.presence_probes,
            FsCall::PresenceListing => &self.presence_listings,
            FsCall::BlobCreate => &self.blob_creates,
            FsCall::BlobRename => &self.blob_renames,
        }
    }

    pub(crate) fn note(&self, call: FsCall) {
        self.counter(call).fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn read(&self) -> FsCallSnapshot {
        self.snapshot(|counter| counter.load(Ordering::Relaxed))
    }

    pub(crate) fn take(&self) -> FsCallSnapshot {
        self.snapshot(|counter| counter.swap(0, Ordering::Relaxed))
    }

    fn snapshot(&self, read: impl Fn(&AtomicU64) -> u64) -> FsCallSnapshot {
        FsCallSnapshot {
            unchanged_stats: read(&self.unchanged_stats),
            presence_probes: read(&self.presence_probes),
            presence_listings: read(&self.presence_listings),
            blob_creates: read(&self.blob_creates),
            blob_renames: read(&self.blob_renames),
        }
    }
}

static COUNTERS: FsCounters = FsCounters::new();

/// Count one call of kind `call`.
pub(crate) fn note(call: FsCall) {
    #[cfg(test)]
    if isolated::note(call) {
        return;
    }
    COUNTERS.note(call);
}

/// A thread's own counters for a test: the process-wide set is bumped by every scan test running
/// beside it, so an exact figure is read from a set only the measuring thread feeds.
#[cfg(test)]
pub(crate) mod isolated {
    use std::cell::RefCell;

    use super::{FsCall, FsCallSnapshot, FsCounters};

    thread_local! {
        static ACTIVE: RefCell<Option<FsCounters>> = const { RefCell::new(None) };
    }

    pub(super) fn note(call: FsCall) -> bool {
        ACTIVE.with(|active| {
            active.borrow().as_ref().is_some_and(|counters| {
                counters.note(call);
                true
            })
        })
    }

    /// Run `work` and return its result with the calls this thread counted while it ran.
    pub(crate) fn measure<T>(work: impl FnOnce() -> T) -> (T, FsCallSnapshot) {
        ACTIVE.with(|active| *active.borrow_mut() = Some(FsCounters::default()));
        let result = work();
        let calls = ACTIVE
            .with(|active| active.borrow_mut().take())
            .map(|counters| counters.take());
        (result, calls.unwrap_or_default())
    }
}

/// The counters at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FsCallSnapshot {
    /// See [`FsCall::UnchangedStat`].
    pub unchanged_stats: u64,
    /// See [`FsCall::PresenceProbe`].
    pub presence_probes: u64,
    /// See [`FsCall::PresenceListing`].
    pub presence_listings: u64,
    /// See [`FsCall::BlobCreate`].
    pub blob_creates: u64,
    /// See [`FsCall::BlobRename`].
    pub blob_renames: u64,
}

impl FsCallSnapshot {
    /// The calls counted so far, without resetting them.
    pub fn read() -> Self {
        COUNTERS.read()
    }

    /// The calls counted since the last take, resetting every counter.
    pub fn take() -> Self {
        COUNTERS.take()
    }

    /// Every counted call.
    pub fn total(&self) -> u64 {
        self.unchanged_stats + self.presence_probes + self.presence_listings + self.blob_creates + self.blob_renames
    }

    /// Counted calls per file over `files` files; `0.0` for none.
    pub fn per_file(&self, files: usize) -> f64 {
        if files == 0 {
            return 0.0;
        }
        self.total() as f64 / files as f64
    }
}

#[cfg(test)]
#[path = "fs_call_stats_tests.rs"]
mod tests;
