//! Process-wide counts of the filesystem calls the scan's per-file path makes, so a profile-free
//! run can say how many calls an unchanged file costs (issues #594, #596).
//!
//! Each counter is a relaxed atomic bumped next to the call it names. The scan resets them when its
//! extract phase starts and logs a [`FsCallSnapshot`] at debug level when it ends. Concurrent scans
//! in one process share the counters, so a figure is exact only for a single scan.

use std::sync::atomic::{AtomicU64, Ordering};

static UNCHANGED_STATS: AtomicU64 = AtomicU64::new(0);
static PRESENCE_PROBES: AtomicU64 = AtomicU64::new(0);
static PRESENCE_LISTINGS: AtomicU64 = AtomicU64::new(0);
static BLOB_CREATES: AtomicU64 = AtomicU64::new(0);
static BLOB_RENAMES: AtomicU64 = AtomicU64::new(0);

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

impl FsCall {
    fn counter(self) -> &'static AtomicU64 {
        match self {
            Self::UnchangedStat => &UNCHANGED_STATS,
            Self::PresenceProbe => &PRESENCE_PROBES,
            Self::PresenceListing => &PRESENCE_LISTINGS,
            Self::BlobCreate => &BLOB_CREATES,
            Self::BlobRename => &BLOB_RENAMES,
        }
    }
}

/// Count one call of kind `call`.
pub(crate) fn note(call: FsCall) {
    call.counter().fetch_add(1, Ordering::Relaxed);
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
        Self {
            unchanged_stats: UNCHANGED_STATS.load(Ordering::Relaxed),
            presence_probes: PRESENCE_PROBES.load(Ordering::Relaxed),
            presence_listings: PRESENCE_LISTINGS.load(Ordering::Relaxed),
            blob_creates: BLOB_CREATES.load(Ordering::Relaxed),
            blob_renames: BLOB_RENAMES.load(Ordering::Relaxed),
        }
    }

    /// The calls counted since the last take, resetting every counter.
    pub fn take() -> Self {
        Self {
            unchanged_stats: UNCHANGED_STATS.swap(0, Ordering::Relaxed),
            presence_probes: PRESENCE_PROBES.swap(0, Ordering::Relaxed),
            presence_listings: PRESENCE_LISTINGS.swap(0, Ordering::Relaxed),
            blob_creates: BLOB_CREATES.swap(0, Ordering::Relaxed),
            blob_renames: BLOB_RENAMES.swap(0, Ordering::Relaxed),
        }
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
