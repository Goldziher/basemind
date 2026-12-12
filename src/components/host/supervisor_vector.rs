//! One vector-store call to a `semantic` helper (ADR-0065).
//!
//! A vector operation is one request with its vectors in the frame body, so unlike an embedding
//! batch it is never split: the answer is a ranking, a count or a state, not one value per row.

use std::sync::Arc;

use basemind_component_protocol::{Request, Response, decode_response};

use super::Supervisor;
use crate::components::host::HostError;

impl Supervisor {
    /// Send one vector-store `request` with `body` to `component`'s helper and decode its answer.
    ///
    /// # Errors
    ///
    /// [`HostError`] from the call (a refused request, a crashed or reaped child, a frame the
    /// helper cannot answer), or from decoding the response header.
    pub fn vector(self: &Arc<Self>, component: &str, request: &Request, body: Vec<u8>) -> Result<Response, HostError> {
        let session = self.session(component)?;
        Ok(decode_response(&session.call_request(request, body)?)?)
    }
}
