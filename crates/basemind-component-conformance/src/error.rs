//! Why a case failed, in the terms the component's author needs to fix it.
//!
//! A conformance failure is a report, not an assertion: each variant carries what the harness
//! observed (the status, the bytes, the descriptor field) rather than a line number in the case,
//! so a component's author can act on the message alone.

use std::time::Duration;

/// A case failure.
#[derive(Debug, thiserror::Error)]
pub enum CaseError {
    /// The component answered something other than the contract says; the message names what it
    /// observed.
    #[error("{0}")]
    Failed(String),
    /// The component did not answer within the session's deadline.
    #[error("{what} did not arrive within {deadline:?}")]
    Timeout {
        /// What the session was waiting for.
        what: String,
        /// The deadline it waited.
        deadline: Duration,
    },
    /// The child could not be started, or its pipes could not be written.
    #[error("the harness could not drive the component: {0}")]
    Io(#[from] std::io::Error),
    /// A frame did not decode, or the stream ended.
    #[error("the component's transport failed: {0}")]
    Frame(#[from] alef_component_runtime::ComponentError),
    /// A frame carried bytes that are not the message they were supposed to be.
    #[error("the {what} does not decode: {detail}")]
    Decode {
        /// Which message the bytes were read as.
        what: &'static str,
        /// What the decoder said.
        detail: String,
    },
    /// The harness itself formed a message it could not encode, which is a bug in this crate.
    #[error("the harness could not encode a message: {0}")]
    Json(#[from] serde_json::Error),
}

impl CaseError {
    /// A failure whose message names what the case observed.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    /// A message that does not decode, with the decoder's own words.
    pub fn decode(what: &'static str, error: impl std::fmt::Display) -> Self {
        Self::Decode {
            what,
            detail: error.to_string(),
        }
    }
}
