//! Per-call cancellation and deadlines, at the core layer so the scanner and a [`crate::source_tree::SourceTree`] can
//! honour the same token as an engine call. The engine adds [`check`](CallControl::check), which
//! maps a stopped call to its own error type (`crate::engine::call_control`).
//!
//! The three objects never merge: the per-engine context holds what every workspace shares, a
//! workspace spec the per-workspace data, and a `CallControl` what one request wants.

use std::time::{Duration, Instant};

use crate::scanner::ScanCancel;

/// A cooperative cancellation flag with child tokens. Clone freely: every clone shares the flag.
///
/// The same flag a scan stops on ([`ScanCancel`]); `From<ScanCancel>` joins the two.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(ScanCancel);

impl CancelToken {
    /// A fresh, untripped token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Trip the token. Idempotent; every call sharing it stops at its next check.
    pub fn cancel(&self) {
        self.0.cancel();
    }

    /// Whether this token, or any ancestor, has been tripped.
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// A token that follows this one and can also be tripped on its own, leaving this one alone.
    pub fn child(&self) -> Self {
        Self(self.0.child())
    }

    /// The scan token over the same flag, for the scanner and the stack-graph resolver.
    pub fn as_scan_cancel(&self) -> &ScanCancel {
        &self.0
    }
}

impl From<ScanCancel> for CancelToken {
    fn from(token: ScanCancel) -> Self {
        Self(token)
    }
}

/// What one call may be stopped by: a [`CancelToken`] and an optional deadline. The default stops
/// nothing, so an operation without a control behaves as before.
#[derive(Clone, Debug, Default)]
pub struct CallControl {
    cancel: CancelToken,
    deadline: Option<Instant>,
}

impl CallControl {
    /// A control that never stops the call.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stop the call when `token` is tripped.
    #[must_use]
    pub fn with_cancel(mut self, token: impl Into<CancelToken>) -> Self {
        self.cancel = token.into();
        self
    }

    /// Stop the call at `deadline`.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Stop the call `timeout` from now. A timeout too large to represent sets no deadline.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.deadline = Instant::now().checked_add(timeout);
        self
    }

    /// The token this control stops on.
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    /// Whether the call must stop: the token is tripped or the deadline has passed.
    pub fn is_stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// The deadline, when one is set.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }
}
