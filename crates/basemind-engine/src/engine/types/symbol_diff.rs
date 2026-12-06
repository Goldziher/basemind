//! Types of `basemind git symbol-diff` (CLI-only, ADR-0047): the symbols that changed between two
//! revisions.

use serde::{Deserialize, Serialize};

use crate::path::RelPath;

/// Arguments of `basemind git symbol-diff` (CLI-only, ADR-0047).
#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolDiffParams {
    /// The older revision.
    pub base: String,
    /// The newer revision; default `HEAD`.
    #[serde(default)]
    pub to: Option<String>,
    /// Only files at this path or under this directory.
    #[serde(default)]
    pub path: Option<RelPath>,
    /// Token budget for the returned changes; default 6000. Overflow is dropped and flagged
    /// `truncated`.
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

/// The 1-based, inclusive line span of a symbol on one side of the diff.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
pub struct SymbolSpan {
    pub start_line: u32,
    pub end_line: u32,
}

/// One symbol that is not the same on both sides.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct SymbolChange {
    /// The file at the newer revision (at the older one, for a removed file).
    pub path: RelPath,
    /// The file's path at the older revision, when the file was renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<RelPath>,
    /// The symbol's name at the newer revision (at the older one, for a removed symbol).
    pub name: String,
    /// The name at the older revision, for a symbol renamed in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_name: Option<String>,
    pub kind: String,
    /// `added`, `removed`, `renamed`, `signature_changed`, `body_changed` or `format_only`.
    pub change: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_span: Option<SymbolSpan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_span: Option<SymbolSpan>,
}

/// The answer of `basemind git symbol-diff`.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct SymbolDiffResponse {
    /// The older revision, resolved to a commit.
    pub base: String,
    /// The newer revision, resolved to a commit.
    pub to: String,
    /// Files in scope that differ between the revisions and have a supported language.
    pub files_changed: u32,
    /// Symbols present on both sides with the same signature and text.
    pub unchanged: u32,
    pub changes: Vec<SymbolChange>,
    /// Set when `max_tokens` dropped trailing changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// Files the diff could not read symbols from, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}
