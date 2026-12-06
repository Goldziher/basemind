//! The engine's view of a per-call [`CallControl`]: the same core object, plus [`CallControl::check`],
//! which maps a stopped call to [`EngineError::Cancelled`] (the stable, retryable kind `cancelled`).
//! A deadline gets no kind of its own yet: a client cannot tell a timeout from a cancel.

use crate::engine::error::EngineError;

pub use crate::call_control::{CallControl, CancelToken};

impl CallControl {
    /// `Ok` while the call may continue.
    ///
    /// # Errors
    ///
    /// [`EngineError::Cancelled`] once the token is tripped or the deadline has passed.
    pub fn check(&self) -> Result<(), EngineError> {
        if self.cancel_token().is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        if self
            .deadline()
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            tracing::debug!("call deadline passed; stopping the operation");
            return Err(EngineError::Cancelled);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "call_control_tests.rs"]
mod tests;
