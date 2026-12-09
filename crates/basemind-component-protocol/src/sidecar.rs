//! How the contract's two calls travel over alef's framed stdio transport.
//!
//! A basemind component is an executable sidecar. Alef keeps it alive and calls it through
//! `invoke_bytes(method, payload)`, one opaque byte payload each way; protocol 2 carries that
//! payload as raw bytes in a binary frame. The contract's two calls map onto it:
//!
//! * `describe()` is `invoke_bytes("describe", [])`; the answer is the encoded
//!   [`Describe`](crate::Describe).
//! * `call(header, body)` is `invoke_bytes("call", pack_call(header, body))`; the answer is the
//!   encoded [`Response`].
//!
//! [`pack_call`] writes the header's length as a little-endian `u32`, then the header (the
//! MessagePack request), then the body (the file bytes the request's ranges index). A sidecar that
//! cannot split a payload answers a non-zero status, which leaves the connection usable.

/// The contract name a basemind component provides: `[[crates.component_contracts]] name` in
/// `alef.toml` (`trait_path` names the Rust trait, not the contract).
pub const CONTRACT: &str = "basemind";

/// The `invoke_bytes` method that carries [`Describe`].
pub const METHOD_DESCRIBE: &str = "describe";

/// The `invoke_bytes` method that carries a request header and its body.
pub const METHOD_CALL: &str = "call";

/// The most payload one frame carries, in bytes: alef's protocol-2 payload cap.
pub const MAX_PAYLOAD: usize = 16 * 1024 * 1024;

/// A `call` payload that cannot be split into a header and a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PayloadError {
    /// Fewer than the four bytes of the header length.
    #[error("call payload is shorter than its 4-byte header length")]
    TooShort,
    /// The header length points past the end of the payload.
    #[error("call header length {declared} exceeds the {available} bytes that follow")]
    HeaderOverrun {
        /// The declared header length.
        declared: u32,
        /// The bytes after the length prefix.
        available: usize,
    },
    /// The header alone does not fit the `u32` length prefix.
    #[error("call header is {0} bytes, which does not fit a u32 length")]
    HeaderTooLarge(usize),
    /// The payload exceeds [`MAX_PAYLOAD`], the most one frame carries.
    #[error("call payload is {0} bytes, over the {MAX_PAYLOAD}-byte frame cap")]
    PayloadTooLarge(usize),
}

/// Pack a `call(header, body)` into one `invoke_bytes` payload.
///
/// # Errors
///
/// [`PayloadError::HeaderTooLarge`] when `header` is longer than `u32::MAX` bytes, and
/// [`PayloadError::PayloadTooLarge`] when the packed payload would exceed [`MAX_PAYLOAD`].
pub fn pack_call(header: &[u8], body: &[u8]) -> Result<Vec<u8>, PayloadError> {
    let length = u32::try_from(header.len()).map_err(|_| PayloadError::HeaderTooLarge(header.len()))?;
    let size = header.len().saturating_add(body.len()).saturating_add(4);
    if size > MAX_PAYLOAD {
        return Err(PayloadError::PayloadTooLarge(size));
    }
    let mut payload = Vec::with_capacity(size);
    payload.extend_from_slice(&length.to_le_bytes());
    payload.extend_from_slice(header);
    payload.extend_from_slice(body);
    Ok(payload)
}

/// Split a payload made by [`pack_call`] into its header and body.
///
/// # Errors
///
/// [`PayloadError`] when the payload is over [`MAX_PAYLOAD`] or shorter than its declared header.
pub fn unpack_call(payload: &[u8]) -> Result<(&[u8], &[u8]), PayloadError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(PayloadError::PayloadTooLarge(payload.len()));
    }
    let (prefix, rest) = payload.split_first_chunk::<4>().ok_or(PayloadError::TooShort)?;
    let declared = u32::from_le_bytes(*prefix);
    let length = usize::try_from(declared).unwrap_or(usize::MAX);
    if length > rest.len() {
        return Err(PayloadError::HeaderOverrun {
            declared,
            available: rest.len(),
        });
    }
    Ok(rest.split_at(length))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_payload_round_trips_its_header_and_body() {
        let packed = pack_call(b"header", b"body").expect("pack");
        assert_eq!(unpack_call(&packed).expect("unpack"), (&b"header"[..], &b"body"[..]));
    }

    #[test]
    fn an_empty_body_is_valid() {
        let packed = pack_call(b"header", b"").expect("pack");
        assert_eq!(unpack_call(&packed).expect("unpack"), (&b"header"[..], &b""[..]));
    }

    #[test]
    fn a_short_or_overrunning_payload_is_refused() {
        assert_eq!(unpack_call(&[0, 0, 0]), Err(PayloadError::TooShort));
        assert_eq!(
            unpack_call(&[4, 0, 0, 0, b'h']),
            Err(PayloadError::HeaderOverrun {
                declared: 4,
                available: 1
            })
        );
    }

    #[test]
    fn a_payload_over_the_frame_cap_is_refused_both_ways() {
        let body = vec![0u8; MAX_PAYLOAD];
        assert_eq!(
            pack_call(b"h", &body),
            Err(PayloadError::PayloadTooLarge(MAX_PAYLOAD + 5))
        );
        let at_cap = pack_call(b"h", &body[..MAX_PAYLOAD - 5]).expect("a payload at the cap packs");
        assert_eq!(at_cap.len(), MAX_PAYLOAD);
        assert!(unpack_call(&at_cap).is_ok());
        let over = vec![0u8; MAX_PAYLOAD + 1];
        assert_eq!(unpack_call(&over), Err(PayloadError::PayloadTooLarge(MAX_PAYLOAD + 1)));
    }
}
