//! The answer of `basemind code impact --diff A..B --symbols`: the files two revisions differ in
//! and the symbols those changes touch, each classified by what changed in it.

use serde::Serialize;

use crate::path::RelPath;

/// What happened to one symbol between the base and the head revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolChangeKind {
    /// The symbol exists at the head and not at the base.
    Added,
    /// The symbol exists at the base and not at the head.
    Removed,
    /// Its signature differs, and so possibly its body.
    SignatureChanged,
    /// Its signature is the same and its code differs.
    BodyChanged,
    /// Only comments and whitespace differ.
    FormatOnly,
}

/// A run of lines of one side, 1-based and inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineSpan {
    pub start: u32,
    pub end: u32,
}

/// One diff hunk that overlaps a changed symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HunkRange {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
}

/// One file the two revisions differ in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    pub path: RelPath,
    /// `added`, `deleted` or `modified`.
    pub status: &'static str,
}

/// One symbol a change touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedSymbol {
    pub path: RelPath,
    pub name: String,
    pub kind: &'static str,
    pub change: SymbolChangeKind,
    /// The symbol's lines at the base; absent for an added symbol.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_span: Option<LineSpan>,
    /// The symbol's lines at the head; absent for a removed symbol.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_span: Option<LineSpan>,
    /// The diff hunks that overlap either span.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hunks: Vec<HunkRange>,
}

/// The symbols two revisions differ in, read from the revisions' git objects: the answer does not
/// depend on what the working tree holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangeImpact {
    /// The commit the change is taken from.
    pub base: String,
    /// The commit the change leads to.
    pub head: String,
    pub files: Vec<ChangedFile>,
    pub symbols: Vec<ChangedSymbol>,
    /// Extensions of changed files whose language has no outline: their symbols are not listed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unresolved_languages: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Files whose symbols could not be compared, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}
