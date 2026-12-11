//! A conformance suite for basemind components (ADR-0063).
//!
//! A component is an executable sidecar that speaks alef's framed stdio transport and basemind's
//! message protocol (`basemind-component-protocol`). Every component — the in-tree
//! `resolver-python`, a third party's, one written by hand against the published schema — is
//! reached by the same host, so the contract that host relies on is worth checking the same way
//! for all of them: spawn the binary, hand it a manifest, and drive the frames the producer
//! documents in `crates/basemind-component-protocol/src/producer.rs`.
//!
//! The suite is a static table of cases ([`cases`]) run against a binary the caller names
//! ([`run`]), one case per fresh process, so a component that wedges a connection cannot hide
//! behind a neighbour. [`Session`] is the harness: it owns the child, the manifest in a temp dir
//! that outlives it, and the deadline every read is bounded by.
//!
//! `basemind-component-fault` is the suite's own test-only component: it misbehaves on request so
//! the cases and the host-visible outcomes beside them are exercised by CI rather than trusted.

mod cases;
mod error;
mod identity;
mod session;
mod suite;

pub use cases::{Case, cases};
pub use error::CaseError;
pub use identity::{Identity, manifest, validate_identity};
pub use session::{Answer, DEFAULT_DEADLINE, Launcher, Session};
pub use suite::{Outcome, run, run_with};
