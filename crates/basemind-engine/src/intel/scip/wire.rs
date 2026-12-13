//! The protobuf wire primitives the SCIP reader needs, over a byte slice.
//!
//! An index is untrusted input: every read is bounds-checked, a varint is capped at ten bytes, a
//! length is checked against what is left in the buffer before it is used, and group wire types
//! (which SCIP never uses) are refused rather than skipped.

use thiserror::Error;

/// Why a message did not decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DecodeError {
    #[error("the message ends inside a field")]
    Truncated,
    #[error("a varint is longer than ten bytes")]
    VarintOverflow,
    #[error("unsupported wire type {0}")]
    WireType(u8),
    #[error("a length-delimited field is longer than the message")]
    Length,
    #[error("a string field is not valid UTF-8")]
    Utf8,
}

/// The wire types a SCIP message uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WireType {
    Varint,
    Fixed64,
    Delimited,
    Fixed32,
}

/// A read position in one message.
pub(super) struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub(super) fn at_end(&self) -> bool {
        self.pos >= self.buf.len()
    }

    /// The next varint.
    pub(super) fn varint(&mut self) -> Result<u64, DecodeError> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = *self.buf.get(self.pos).ok_or(DecodeError::Truncated)?;
            self.pos += 1;
            if shift == 63 && byte > 1 {
                return Err(DecodeError::VarintOverflow);
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(DecodeError::VarintOverflow)
    }

    /// The next field's number and wire type.
    pub(super) fn field(&mut self) -> Result<(u32, WireType), DecodeError> {
        let tag = self.varint()?;
        let number = u32::try_from(tag >> 3).map_err(|_| DecodeError::VarintOverflow)?;
        let wire = match tag & 7 {
            0 => WireType::Varint,
            1 => WireType::Fixed64,
            2 => WireType::Delimited,
            5 => WireType::Fixed32,
            other => return Err(DecodeError::WireType(u8::try_from(other).unwrap_or(u8::MAX))),
        };
        Ok((number, wire))
    }

    /// The payload of a length-delimited field.
    pub(super) fn delimited(&mut self) -> Result<&'a [u8], DecodeError> {
        let len = usize::try_from(self.varint()?).map_err(|_| DecodeError::Length)?;
        let end = self.pos.checked_add(len).ok_or(DecodeError::Length)?;
        let slice = self.buf.get(self.pos..end).ok_or(DecodeError::Length)?;
        self.pos = end;
        Ok(slice)
    }

    /// A length-delimited field read as UTF-8 text.
    pub(super) fn string(&mut self) -> Result<&'a str, DecodeError> {
        std::str::from_utf8(self.delimited()?).map_err(|_| DecodeError::Utf8)
    }

    /// Skip the value of a field of `wire`.
    pub(super) fn skip(&mut self, wire: WireType) -> Result<(), DecodeError> {
        match wire {
            WireType::Varint => {
                self.varint()?;
            }
            WireType::Fixed64 => self.advance(8)?,
            WireType::Fixed32 => self.advance(4)?,
            WireType::Delimited => {
                self.delimited()?;
            }
        }
        Ok(())
    }

    fn advance(&mut self, len: usize) -> Result<(), DecodeError> {
        let end = self.pos.checked_add(len).ok_or(DecodeError::Truncated)?;
        if end > self.buf.len() {
            return Err(DecodeError::Truncated);
        }
        self.pos = end;
        Ok(())
    }
}

/// Append `value` as a varint. Used by the test fixture builder and the round-trip tests.
#[cfg(test)]
pub(super) fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
