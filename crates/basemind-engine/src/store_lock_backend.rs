//! The workspace write lock behind a trait: [`WorkspaceLock`], and [`FlockLock`], today's advisory
//! `.basemind/.lock` flock with its holder sidecar.
//!
//! A custom lock stands in where `flock` is unreliable (some network mounts). It must still exclude
//! a second process: the index database holds its own exclusive lock, so a lock that grants twice
//! does not make a second store open on one workspace succeed.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::store::StoreError;
use crate::store_lock::{LockGuard, LockHolder, acquire_lock_as, try_acquire_lock_as};

/// How long a timed acquire sleeps between attempts.
const RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// A held workspace lock. Dropping the guard releases it.
pub trait WorkspaceLockGuard: Send {}

impl WorkspaceLockGuard for LockGuard {}

/// Grants the exclusive write lock of one workspace.
pub trait WorkspaceLock: Send + Sync {
    /// Take the lock of the workspace whose `.basemind` directory is `basemind_dir`, recording
    /// `holder`. `wait` is how long to wait for a holder to release: `None` is the lock's default
    /// wait, `Some(Duration::ZERO)` a single attempt. Contention is [`StoreError::Locked`].
    fn acquire(
        &self,
        basemind_dir: &Path,
        holder: LockHolder,
        wait: Option<Duration>,
    ) -> Result<Box<dyn WorkspaceLockGuard>, StoreError>;
}

/// The default [`WorkspaceLock`]: an advisory `flock` on `<basemind_dir>/.lock`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FlockLock;

impl WorkspaceLock for FlockLock {
    fn acquire(
        &self,
        basemind_dir: &Path,
        holder: LockHolder,
        wait: Option<Duration>,
    ) -> Result<Box<dyn WorkspaceLockGuard>, StoreError> {
        let guard = match wait {
            None => acquire_lock_as(basemind_dir, holder)?,
            Some(wait) => acquire_within(basemind_dir, holder, wait)?,
        };
        Ok(Box::new(guard))
    }
}

/// Try for `wait`, with one attempt at least.
fn acquire_within(basemind_dir: &Path, holder: LockHolder, wait: Duration) -> Result<LockGuard, StoreError> {
    let deadline = Instant::now() + wait;
    loop {
        let outcome = try_acquire_lock_as(basemind_dir, holder);
        if !matches!(outcome, Err(StoreError::Locked { .. })) {
            return outcome;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return outcome;
        }
        std::thread::sleep(RETRY_INTERVAL.min(remaining));
    }
}

#[cfg(test)]
#[path = "store_lock_backend_tests.rs"]
mod tests;
