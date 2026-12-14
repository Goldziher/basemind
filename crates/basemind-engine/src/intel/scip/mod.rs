//! SCIP index ingestion (feature `code-intel-scip`, issues #809, #810, #811).
//!
//! A SCIP index is the output of a language's own indexer (`scip-go`, `scip-typescript`, ...): every
//! definition and reference in the files it covers, with byte-exact positions and symbols joined
//! across files. This module reads one and turns it into the definition and reference edges the
//! index stores, behind the opt-in `[code_intel.external_indexes]` table
//! ([`crate::config::ExternalIndexesConfig`]); nothing here runs unless an index is configured.
//!
//! - [`wire`], [`proto`] and [`reader`] decode the protobuf by hand and stream it: one document in
//!   memory at a time, every length checked before it allocates.
//! - [`paths`] confines the index to the repository; [`position`] converts SCIP positions to bytes.
//! - [`family`] lists the names an indexer leaves unspelled in source (`new` for `initialize`, `Foo()`
//!   for `__init__`), which the freshness check must not read as a mismatch.
//! - [`fresh`] decides whether a document still describes the file on disk, and [`symbol`] reads the
//!   names the check compares against.
//! - [`hiedb`] and [`indexstore`] read the two compiler indexes that are not SCIP (Haskell, Swift and
//!   Objective-C) through their tools' text output; [`compiler_edges`] turns their line and column
//!   sites into byte-offset edges under the same freshness rule and [`compiler`] hands them to the stage.
//! - [`ingest`] runs the two passes (definitions, then references) and hands each fresh document's
//!   edges to the caller; [`stage`] writes them to the index with SCIP provenance and
//!   [`fingerprint`] identifies the index file cheaply.

pub mod capture;
pub mod compiler;
pub mod compiler_edges;
pub mod family;
pub mod fingerprint;
pub mod fresh;
pub mod hiedb;
pub mod indexstore;
pub mod ingest;
pub mod paths;
pub mod position;
pub mod proto;
pub mod reader;
pub mod stage;
pub mod symbol;
pub mod wire;

#[cfg(test)]
mod families_tests;
#[cfg(test)]
mod fixture;
