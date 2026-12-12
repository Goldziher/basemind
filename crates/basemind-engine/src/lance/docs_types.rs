//! The answer shapes `docs_search` returns, re-exported from the ungated module that holds them.
//!
//! They live in [`crate::docs_types`] so a `slim` core can answer the tool without the document
//! tier (ADR-0064); this path stays for the ranking engine and every existing caller.

pub use crate::docs_types::*;
