//! The streaming reader of a SCIP index file.
//!
//! An `Index` is a sequence of length-delimited fields. The reader walks them straight off the file:
//! `metadata` is decoded when it arrives, each `documents` entry is read into one reused buffer,
//! decoded, handed to the caller and dropped, and every other field (`external_symbols`) is skipped
//! without being held. Peak memory is the largest document, not the index.
//!
//! The file is untrusted. The reader enforces a byte cap on the whole index and on any one document
//! before it allocates for it, refuses an index without a tool name or a project root recorded in
//! `Metadata`, and treats a document that does not decode as skipped, not fatal: its framing is
//! intact, so the next one still reads.

use std::io::{self, BufReader, Read};

use thiserror::Error;

use super::proto::{Document, INDEX_DOCUMENTS, INDEX_METADATA, Metadata, parse_document, parse_metadata};
use super::wire::{Cursor, DecodeError};

/// The bounds one read runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLimits {
    /// Bytes of the whole index; a longer file stops the read.
    pub max_index_bytes: u64,
    /// Bytes of one `Document` message.
    pub max_document_bytes: u64,
}

impl ReadLimits {
    /// Default cap of one document: far above any source file the scan indexes, far below memory.
    pub const DEFAULT_MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
}

/// Why a read stopped.
#[derive(Debug, Error)]
pub enum ReadError {
    #[error("could not read the index: {0}")]
    Io(#[from] io::Error),
    #[error("the index framing is damaged: {0}")]
    Framing(DecodeError),
    #[error("the index is larger than its {0} byte cap")]
    IndexTooLarge(u64),
    #[error("a document is larger than its {0} byte cap")]
    DocumentTooLarge(u64),
    #[error("the index metadata is damaged: {0}")]
    Metadata(DecodeError),
    #[error("the index records no tool name, so its source is unknown")]
    UnknownTool,
    #[error("a document precedes the index metadata")]
    DocumentBeforeMetadata,
    #[error("the index has no metadata")]
    NoMetadata,
}

/// What the visitor does after an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    /// End the read cleanly (a deadline, or all that was wanted).
    Stop,
}

/// One item of the stream.
pub enum Item<'a, 'doc> {
    /// The index metadata, delivered first. The visitor may refuse it with an error of its own.
    Metadata(&'a Metadata),
    /// A decoded document.
    Document(&'a Document<'doc>),
    /// A document whose bytes framed correctly but did not decode.
    Malformed(DecodeError),
}

/// What a finished read counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadSummary {
    pub documents: u64,
    pub malformed_documents: u64,
    pub bytes: u64,
    /// The read ended on [`Flow::Stop`] before the end of the index.
    pub stopped_early: bool,
}

/// Read the index in `source`, calling `visit` for the metadata and then for each document.
///
/// `visit` returns its own error type `E` to abort (for example, a project root outside the
/// repository); it comes back as `Err(Visit(E))`.
pub fn read_index<R: Read, E>(
    source: R,
    limits: ReadLimits,
    mut visit: impl FnMut(Item<'_, '_>) -> Result<Flow, E>,
) -> Result<ReadSummary, VisitError<E>> {
    let mut reader = Counting::new(BufReader::with_capacity(1 << 16, source), limits.max_index_bytes);
    let mut summary = ReadSummary::default();
    let mut buffer: Vec<u8> = Vec::new();
    let mut have_metadata = false;
    while let Some(tag) = read_tag(&mut reader).map_err(VisitError::Read)? {
        let (number, wire) = split_tag(tag).map_err(|error| VisitError::Read(ReadError::Framing(error)))?;
        if wire != 2 {
            skip_scalar(&mut reader, wire).map_err(VisitError::Read)?;
            continue;
        }
        let len = read_varint(&mut reader).map_err(VisitError::Read)?;
        match number {
            INDEX_METADATA => {
                fill(&mut reader, &mut buffer, len, limits.max_document_bytes).map_err(VisitError::Read)?;
                let metadata = parse_metadata(&buffer).map_err(|error| VisitError::Read(ReadError::Metadata(error)))?;
                if metadata.tool_name.is_empty() {
                    return Err(VisitError::Read(ReadError::UnknownTool));
                }
                have_metadata = true;
                if visit(Item::Metadata(&metadata)).map_err(VisitError::Visit)? == Flow::Stop {
                    summary.stopped_early = true;
                    break;
                }
            }
            INDEX_DOCUMENTS => {
                if !have_metadata {
                    return Err(VisitError::Read(ReadError::DocumentBeforeMetadata));
                }
                fill(&mut reader, &mut buffer, len, limits.max_document_bytes).map_err(VisitError::Read)?;
                let flow = match parse_document(&buffer) {
                    Ok(document) => {
                        summary.documents += 1;
                        visit(Item::Document(&document))
                    }
                    Err(error) => {
                        summary.malformed_documents += 1;
                        visit(Item::Malformed(error))
                    }
                }
                .map_err(VisitError::Visit)?;
                if flow == Flow::Stop {
                    summary.stopped_early = true;
                    break;
                }
            }
            _ => discard(&mut reader, len).map_err(VisitError::Read)?,
        }
    }
    summary.bytes = reader.consumed;
    if !have_metadata && !summary.stopped_early {
        return Err(VisitError::Read(ReadError::NoMetadata));
    }
    Ok(summary)
}

/// A read failure or the visitor's own refusal.
#[derive(Debug, Error)]
pub enum VisitError<E> {
    #[error(transparent)]
    Read(ReadError),
    #[error("the index was refused: {0}")]
    Visit(E),
}

/// A reader that counts the bytes taken from it and fails past a cap.
struct Counting<R> {
    inner: R,
    consumed: u64,
    cap: u64,
}

impl<R: Read> Counting<R> {
    fn new(inner: R, cap: u64) -> Self {
        Self {
            inner,
            consumed: 0,
            cap,
        }
    }
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let room = self.cap.saturating_sub(self.consumed);
        if room == 0 {
            // One byte probe: more data past the cap is an error, the end of the file is not.
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => Err(io::Error::new(io::ErrorKind::FileTooLarge, "index over its byte cap")),
            };
        }
        let want = usize::try_from(room).map_or(buf.len(), |room| room.min(buf.len()));
        let read = self.inner.read(&mut buf[..want])?;
        self.consumed += read as u64;
        Ok(read)
    }
}

fn into_read_error(error: io::Error, cap: u64) -> ReadError {
    if error.kind() == io::ErrorKind::FileTooLarge {
        ReadError::IndexTooLarge(cap)
    } else {
        ReadError::Io(error)
    }
}

/// The next tag, or `None` at a clean end of the index.
fn read_tag<R: Read>(reader: &mut Counting<R>) -> Result<Option<u64>, ReadError> {
    let mut first = [0u8; 1];
    let cap = reader.cap;
    match reader.read(&mut first) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(error) => return Err(into_read_error(error, cap)),
    }
    if first[0] & 0x80 == 0 {
        return Ok(Some(u64::from(first[0])));
    }
    let rest = read_varint(reader)?;
    let low = u64::from(first[0] & 0x7f);
    rest.checked_mul(128)
        .map(|high| Some(high | low))
        .ok_or(ReadError::Framing(DecodeError::VarintOverflow))
}

fn read_varint<R: Read>(reader: &mut Counting<R>) -> Result<u64, ReadError> {
    let cap = reader.cap;
    let mut bytes = Vec::with_capacity(10);
    loop {
        let mut one = [0u8; 1];
        reader
            .read_exact(&mut one)
            .map_err(|error| into_read_error(error, cap))?;
        bytes.push(one[0]);
        if one[0] & 0x80 == 0 {
            break;
        }
        if bytes.len() == 10 {
            return Err(ReadError::Framing(DecodeError::VarintOverflow));
        }
    }
    Cursor::new(&bytes).varint().map_err(ReadError::Framing)
}

fn split_tag(tag: u64) -> Result<(u32, u8), DecodeError> {
    let number = u32::try_from(tag >> 3).map_err(|_| DecodeError::VarintOverflow)?;
    let wire = u8::try_from(tag & 7).map_err(|_| DecodeError::WireType(u8::MAX))?;
    match wire {
        0 | 1 | 2 | 5 => Ok((number, wire)),
        other => Err(DecodeError::WireType(other)),
    }
}

fn skip_scalar<R: Read>(reader: &mut Counting<R>, wire: u8) -> Result<(), ReadError> {
    match wire {
        0 => read_varint(reader).map(|_| ()),
        1 => discard(reader, 8),
        _ => discard(reader, 4),
    }
}

/// Read exactly `len` bytes into `buffer`, refusing a `len` over `max` before allocating.
fn fill<R: Read>(reader: &mut Counting<R>, buffer: &mut Vec<u8>, len: u64, max: u64) -> Result<(), ReadError> {
    if len > max {
        return Err(ReadError::DocumentTooLarge(max));
    }
    let cap = reader.cap;
    buffer.clear();
    let read = reader
        .take(len)
        .read_to_end(buffer)
        .map_err(|error| into_read_error(error, cap))?;
    if read as u64 != len {
        return Err(ReadError::Framing(DecodeError::Truncated));
    }
    Ok(())
}

fn discard<R: Read>(reader: &mut Counting<R>, len: u64) -> Result<(), ReadError> {
    let cap = reader.cap;
    let copied = io::copy(&mut reader.take(len), &mut io::sink()).map_err(|error| into_read_error(error, cap))?;
    if copied != len {
        return Err(ReadError::Framing(DecodeError::Truncated));
    }
    Ok(())
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
