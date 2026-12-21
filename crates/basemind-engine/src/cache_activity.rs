//! When this process last wrote the cache, so maintenance can wait for a quiet moment.
//!
//! The daemon's blob sweep reads every workspace's index and walks the blob store: seconds of CPU on
//! a large cache. Run on its hourly clock regardless of what else is happening, it lands in the
//! middle of a scan's tail or in an otherwise idle stretch right after one. The sweep is not urgent
//! (blobs younger than the sweep grace are kept anyway), so the daemon asks [`quiet_for`] and waits
//! until the index has stopped changing.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The instant [`note_write`] and [`quiet_for`] measure from, fixed at first use.
static ORIGIN: OnceLock<Instant> = OnceLock::new();

/// Milliseconds after [`ORIGIN`] of the latest write, plus one; zero while nothing was written.
static LAST_WRITE: AtomicU64 = AtomicU64::new(0);

fn origin() -> Instant {
    *ORIGIN.get_or_init(Instant::now)
}

/// Record that this process just persisted an index flush.
pub(crate) fn note_write() {
    let millis = u64::try_from(origin().elapsed().as_millis()).unwrap_or(u64::MAX - 1);
    LAST_WRITE.store(millis + 1, Ordering::Release);
}

/// How long ago this process last persisted an index flush; [`Duration::MAX`] when it never did.
#[must_use]
pub fn quiet_for() -> Duration {
    quiet_since(origin().elapsed(), LAST_WRITE.load(Ordering::Acquire))
}

/// [`quiet_for`] at `now` after the origin, for a latest write stored as `last` (see [`LAST_WRITE`]).
fn quiet_since(now: Duration, last: u64) -> Duration {
    match last.checked_sub(1) {
        None => Duration::MAX,
        Some(millis) => now.saturating_sub(Duration::from_millis(millis)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that never wrote is quiet for as long as anyone asks; a write makes the quiet
    /// stretch the time since it, and a clock reading before the write cannot go negative.
    #[test]
    fn quiet_time_is_measured_from_the_latest_write() {
        assert_eq!(quiet_since(Duration::from_secs(90), 0), Duration::MAX);
        assert_eq!(quiet_since(Duration::from_secs(90), 30_001), Duration::from_secs(60));
        assert_eq!(quiet_since(Duration::from_secs(10), 30_001), Duration::ZERO);
    }

    /// A write is seen at once: right after `note_write` the process is not quiet for a minute.
    #[test]
    fn a_write_ends_the_quiet() {
        note_write();
        assert!(quiet_for() < Duration::from_secs(60));
    }
}
