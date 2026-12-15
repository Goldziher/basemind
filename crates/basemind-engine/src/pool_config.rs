//! The bounds of a pool of hot workspaces: how many stay open, how many keep a read stack, and how
//! long an idle read stack is kept.
//!
//! A host that serves several repositories from one process (the daemon, a language server, an IDE
//! backend) holds each workspace's writer store open so exactly one process owns its index lock. The
//! pool is bounded because every open store holds file descriptors and an index lock, and every
//! read stack is an O(corpus) resident structure. This module holds the three numbers as plain
//! values a constructor takes; it reads no environment variable. The `basemind` crate's CLI layer
//! reads `BASEMIND_WARM_READ_STACKS` and passes the result in (ADR-0050).

use std::time::Duration;

use crate::permit_gate::PermitGate;

/// Default number of workspaces a pool keeps hot at once. A cold workspace opened past this evicts
/// the least-recently-used entry, which re-opens lazily on its next request.
pub const DEFAULT_HOT_CAP: usize = 4;

/// Default number of hosted READ STACKS kept warm at once, deliberately far below
/// [`DEFAULT_HOT_CAP`], which governs something much cheaper.
///
/// A hot entry is an open store handle. A warm read stack is an O(corpus) resident structure per
/// workspace (the in-RAM code map, term index, git caches, vector store, embedder), so letting one
/// grow per hot entry multiplies the whole read stack by the hot cap. Three lets a developer
/// alternate between a couple of repositories without paying a rebuild, and a rebuild is transparent
/// anyway: dropping a stack changes latency, not answers.
pub const DEFAULT_WARM_READ_STACK_CAP: usize = 3;

/// How long a hosted read stack may sit unrequested before the pool drops it while keeping the
/// workspace's hot store entry.
///
/// Not shorter, because the warm cap, not this clock, bounds memory, and a rebuild runs a catch-up
/// scan over everything edited while the stack was shed.
pub const DEFAULT_READ_STACK_IDLE_TTL: Duration = Duration::from_secs(10 * 60);

/// Default number of scans a host runs at once. A burst of rescans across workspaces once took every
/// thread of the daemon's blocking pool and queued every read behind the scans.
pub const DEFAULT_SCAN_SLOTS: usize = 4;

/// How long a scan waits for the blob sweep or for another scan of its workspace before it gives up
/// with a busy error instead of holding its caller indefinitely.
pub const DEFAULT_SCAN_WAIT: Duration = Duration::from_secs(60);

/// Cores per read-stack build that may run at once.
const CORES_PER_BUILD: usize = 4;

/// Read-stack builds that may run at once, at most. Each holds an O(corpus) map while it runs, and
/// the default keeps three read stacks warm, so a fourth build at once would build a stack the warm
/// cap drops as soon as it lands.
const MAX_BUILD_SLOTS: usize = 3;

/// How many read-stack builds may run at once on a machine with `cores` cores: one per
/// [`CORES_PER_BUILD`] cores, at least one and at most [`MAX_BUILD_SLOTS`].
pub fn build_slots_for(cores: usize) -> usize {
    (cores / CORES_PER_BUILD).clamp(1, MAX_BUILD_SLOTS)
}

/// [`build_slots_for`] this machine's cores.
pub fn default_build_slots() -> usize {
    build_slots_for(std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get))
}

/// The bounds of one workspace pool. Defaults are the daemon's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PoolConfig {
    /// Workspaces kept hot at once; at least one.
    pub hot_cap: usize,
    /// Hosted read stacks kept warm at once; at least one.
    pub warm_read_stack_cap: usize,
    /// How long a read stack may sit unrequested before it is shed.
    pub read_stack_idle_ttl: Duration,
    /// Scans that may run at once; at least one.
    pub scan_slots: usize,
    /// Read-stack builds that may run at once; at least one.
    pub build_slots: usize,
    /// How long a scan waits for the blob sweep or another scan of its workspace.
    pub scan_wait: Duration,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            hot_cap: DEFAULT_HOT_CAP,
            warm_read_stack_cap: DEFAULT_WARM_READ_STACK_CAP,
            read_stack_idle_ttl: DEFAULT_READ_STACK_IDLE_TTL,
            scan_slots: DEFAULT_SCAN_SLOTS,
            build_slots: default_build_slots(),
            scan_wait: DEFAULT_SCAN_WAIT,
        }
    }
}

impl PoolConfig {
    /// The hot cap, with zero raised to one: a pool that holds no workspace could not serve a scan.
    #[must_use]
    pub fn with_hot_cap(mut self, hot_cap: usize) -> Self {
        self.hot_cap = hot_cap.max(1);
        self
    }

    /// The warm read-stack cap, with zero raised to one.
    #[must_use]
    pub fn with_warm_read_stack_cap(mut self, warm_read_stack_cap: usize) -> Self {
        self.warm_read_stack_cap = warm_read_stack_cap.max(1);
        self
    }

    /// The scan slots, with zero raised to one.
    #[must_use]
    pub fn with_scan_slots(mut self, scan_slots: usize) -> Self {
        self.scan_slots = scan_slots.max(1);
        self
    }

    /// The read-stack build slots, with zero raised to one.
    #[must_use]
    pub fn with_build_slots(mut self, build_slots: usize) -> Self {
        self.build_slots = build_slots.max(1);
        self
    }

    /// How long a scan waits before it reports the workspace busy.
    #[must_use]
    pub fn with_scan_wait(mut self, scan_wait: Duration) -> Self {
        self.scan_wait = scan_wait;
        self
    }

    /// A gate of [`Self::scan_slots`] permits for the scans of a synchronous host.
    pub fn scan_gate(&self) -> PermitGate {
        PermitGate::new(self.scan_slots)
    }

    /// A gate of [`Self::build_slots`] permits for the read-stack builds of a synchronous host.
    pub fn build_gate(&self) -> PermitGate {
        PermitGate::new(self.build_slots)
    }

    /// The idle clock of a hosted read stack.
    #[must_use]
    pub fn with_read_stack_idle_ttl(mut self, read_stack_idle_ttl: Duration) -> Self {
        self.read_stack_idle_ttl = read_stack_idle_ttl;
        self
    }
}

/// A warm read-stack cap from an override's text: [`DEFAULT_WARM_READ_STACK_CAP`] when there is no
/// override, or it is zero or not a number.
pub fn warm_read_stack_cap_from(raw: Option<&str>) -> usize {
    raw.and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|cap| *cap > 0)
        .unwrap_or(DEFAULT_WARM_READ_STACK_CAP)
}

/// A scan wait from an override's text in whole seconds: [`DEFAULT_SCAN_WAIT`] when there is no
/// override, or it is zero or not a number.
pub fn scan_wait_from(raw: Option<&str>) -> Duration {
    raw.and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map_or(DEFAULT_SCAN_WAIT, Duration::from_secs)
}

#[cfg(test)]
#[path = "pool_config_tests.rs"]
mod tests;
