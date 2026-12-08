//! A counting permit gate with a plain blocking acquire: how many scans or builds of a host may run
//! at once.
//!
//! Built on `std::sync` only, so it carries no async runtime into the engine (ADR-0039). A host that
//! waits on a runtime wraps [`PermitGate::try_acquire`] or [`PermitGate::acquire_timeout`] in its own
//! waiting, as the daemon does with its semaphores; a synchronous host calls [`PermitGate::acquire`].
//! A [`Permit`] owns a handle to its gate, so it moves into the thread that does the work and frees
//! its slot when that work ends, whichever way it ends.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Called after a slot is freed, so a host that waits on a runtime can wake its waiters.
type ReleaseHook = Arc<dyn Fn() + Send + Sync>;

struct Slots {
    limit: usize,
    in_use: Mutex<usize>,
    freed: Condvar,
    on_release: Option<ReleaseHook>,
}

impl std::fmt::Debug for Slots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Slots")
            .field("limit", &self.limit)
            .field("in_use", &*self.lock())
            .field("on_release", &self.on_release.is_some())
            .finish()
    }
}

impl Slots {
    fn lock(&self) -> MutexGuard<'_, usize> {
        self.in_use.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A fixed number of slots; a clone shares them.
#[derive(Debug, Clone)]
pub struct PermitGate {
    slots: Arc<Slots>,
}

/// One slot of a [`PermitGate`], freed on drop.
#[derive(Debug)]
pub struct Permit {
    slots: Arc<Slots>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        *self.slots.lock() -= 1;
        self.slots.freed.notify_all();
        if let Some(on_release) = &self.slots.on_release {
            on_release();
        }
    }
}

impl PermitGate {
    /// A gate of `limit` slots, with zero raised to one: a gate nothing can pass would wedge its host.
    pub fn new(limit: usize) -> Self {
        Self::build(limit, None)
    }

    /// A gate of `limit` slots that calls `on_release` after each slot is freed. A host that waits on
    /// an async runtime passes a wake-up here, so its waiters retry [`Self::try_acquire`] without the
    /// engine knowing the runtime.
    pub fn with_release_hook(limit: usize, on_release: impl Fn() + Send + Sync + 'static) -> Self {
        Self::build(limit, Some(Arc::new(on_release)))
    }

    fn build(limit: usize, on_release: Option<ReleaseHook>) -> Self {
        Self {
            slots: Arc::new(Slots {
                limit: limit.max(1),
                in_use: Mutex::new(0),
                freed: Condvar::new(),
                on_release,
            }),
        }
    }

    /// The number of slots.
    pub fn limit(&self) -> usize {
        self.slots.limit
    }

    /// Slots taken now.
    pub fn in_use(&self) -> usize {
        *self.slots.lock()
    }

    /// A slot, waiting for one when all are taken. The wait is recorded on the current `op` span.
    pub fn acquire(&self) -> Permit {
        if let Some(permit) = self.try_acquire() {
            return permit;
        }
        let started = Instant::now();
        let mut in_use = self.slots.lock();
        while *in_use >= self.slots.limit {
            in_use = self.slots.freed.wait(in_use).unwrap_or_else(PoisonError::into_inner);
        }
        *in_use += 1;
        drop(in_use);
        crate::spans::record_wait(started.elapsed());
        self.permit()
    }

    /// A slot if one is free now.
    pub fn try_acquire(&self) -> Option<Permit> {
        let mut in_use = self.slots.lock();
        if *in_use >= self.slots.limit {
            return None;
        }
        *in_use += 1;
        drop(in_use);
        Some(self.permit())
    }

    /// A slot, waiting at most `wait` for one; `None` when none was freed in time. A `wait` too long
    /// to represent as a deadline waits without one, as [`Self::acquire`] does.
    pub fn acquire_timeout(&self, wait: Duration) -> Option<Permit> {
        if let Some(permit) = self.try_acquire() {
            return Some(permit);
        }
        let started = Instant::now();
        let deadline = started.checked_add(wait);
        let mut in_use = self.slots.lock();
        while *in_use >= self.slots.limit {
            in_use = match deadline {
                None => self.slots.freed.wait(in_use).unwrap_or_else(PoisonError::into_inner),
                Some(deadline) => {
                    let remaining = deadline.checked_duration_since(Instant::now())?;
                    self.slots
                        .freed
                        .wait_timeout(in_use, remaining)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
        *in_use += 1;
        drop(in_use);
        crate::spans::record_wait(started.elapsed());
        Some(self.permit())
    }

    fn permit(&self) -> Permit {
        Permit {
            slots: Arc::clone(&self.slots),
        }
    }
}

#[cfg(test)]
#[path = "permit_gate_tests.rs"]
mod tests;
