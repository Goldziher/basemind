//! The async wait over the engine's plain permit gate: the engine owns the slots, this layer owns how
//! a task waits for one.
//!
//! The engine gates carry no runtime (ADR-0039). A gate built here wakes a [`Notify`] each time a slot
//! is freed, and a waiter retries its `try_` call until one succeeds.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "comms")]
use crate::permit_gate::{Permit, PermitGate};
use tokio::sync::Notify;

/// The wake-up a gate's release hook fires.
pub(crate) type Freed = Arc<Notify>;

/// A fresh wake-up and the hook that fires it.
pub(crate) fn wake_on_release() -> (Freed, impl Fn() + Send + Sync + 'static) {
    let freed: Freed = Arc::new(Notify::new());
    let wake = Arc::clone(&freed);
    (freed, move || wake.notify_waiters())
}

/// Retry `take` each time `freed` fires until it yields a value. The wake-up is armed before each
/// attempt, so a slot freed between the attempt and the wait is not missed.
pub(crate) async fn wait_for<T>(freed: &Notify, mut take: impl FnMut() -> Option<T>) -> T {
    loop {
        let notified = freed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(value) = take() {
            return value;
        }
        notified.await;
    }
}

/// A [`PermitGate`] whose slots a task waits for without holding a thread. A clone shares the slots.
///
/// Built only for hosted work that waits asynchronously ([`crate::comms`]): a build without that
/// front end admits work through the engine's synchronous gates, so this module would otherwise
/// carry an unused type into every build.
#[cfg(feature = "comms")]
#[derive(Clone)]
pub(crate) struct AsyncGate {
    gate: PermitGate,
    freed: Freed,
}

#[cfg(feature = "comms")]
impl AsyncGate {
    /// A gate of `limit` slots, with zero raised to one.
    pub(crate) fn new(limit: usize) -> Self {
        let (freed, wake) = wake_on_release();
        Self {
            gate: PermitGate::with_release_hook(limit, wake),
            freed,
        }
    }

    /// Slots free now.
    #[cfg(test)]
    pub(crate) fn available(&self) -> usize {
        self.gate.limit().saturating_sub(self.gate.in_use())
    }

    /// A slot, waiting for one when all are taken. The wait is recorded on the current `op` span.
    pub(crate) async fn acquire(&self) -> Permit {
        if let Some(permit) = self.gate.try_acquire() {
            return permit;
        }
        let started = std::time::Instant::now();
        let permit = wait_for(&self.freed, || self.gate.try_acquire()).await;
        crate::spans::record_wait(started.elapsed());
        permit
    }

    /// A slot, waiting at most `wait` for one; `None` when none was freed in time.
    pub(crate) async fn acquire_timeout(&self, wait: Duration) -> Option<Permit> {
        timeout(wait, self.acquire()).await
    }
}

/// `work` if it finishes within `wait`.
pub(crate) async fn timeout<T>(wait: Duration, work: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(wait, work).await.ok()
}

#[cfg(all(test, feature = "comms"))]
#[path = "async_gate_tests.rs"]
mod tests;
