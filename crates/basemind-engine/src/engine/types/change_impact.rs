//! The answer of `basemind code impact --diff A..B --symbols`: the files two revisions differ in
//! and the symbols those changes touch, each classified by what changed in it.

use serde::{Deserialize, Serialize};

use crate::path::RelPath;

/// What happened to one symbol between the base and the head revision.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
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
    /// The symbol's file was renamed and its text is the same.
    Moved,
}

/// A run of lines of one side, 1-based and inclusive.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
pub struct LineSpan {
    pub start: u32,
    pub end: u32,
}

/// One diff hunk that overlaps a changed symbol.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
pub struct HunkRange {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
}

/// One file the two revisions differ in.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    pub path: RelPath,
    /// `added`, `deleted`, `modified` or `renamed`.
    pub status: String,
    /// The path at the base revision, for a renamed file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<RelPath>,
}

/// One call site of a changed symbol, in the revision whose index supplied the dependents.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct DependentCaller {
    pub path: RelPath,
    /// 1-based line of the call site.
    pub line: u32,
}

/// Who depends on a changed symbol in the revision that defines it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct SymbolDependents {
    /// `head` for a symbol present at the head revision, `base` for a removed one.
    pub side: String,
    /// The commit of the index these dependents were read from.
    pub revision: String,
    /// Direct call sites of the symbol in that revision, by file and line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callers: Vec<DependentCaller>,
    /// Files importing the file that defines the symbol, one import hop away.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub importers: Vec<RelPath>,
    /// Caller and importer files carrying the `test` path role.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<RelPath>,
    /// A dependents list stopped at its cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// One symbol a change touches.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct ChangedSymbol {
    pub path: RelPath,
    /// The file's path at the base revision, when it was renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<RelPath>,
    pub name: String,
    pub kind: String,
    /// Stable across revisions while the container chain, name, kind and parameter types do not
    /// change; read from the head side, or from the base side for a removed symbol.
    pub symbol_id: String,
    /// The qualified name of the symbol holding this one, absent at the top level of a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    pub change: SymbolChangeKind,
    /// The symbol's lines at the base; absent for an added symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_span: Option<LineSpan>,
    /// The symbol's lines at the head; absent for a removed symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_span: Option<LineSpan>,
    /// The diff hunks that overlap either span.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hunks: Vec<HunkRange>,
    /// The files that call or import the symbol, read from the index that holds its revision; absent
    /// when no index for that revision is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependents: Option<SymbolDependents>,
}

/// The symbols two revisions differ in, read from the revisions' git objects: the symbols do not
/// depend on what the working tree holds. Each symbol's `dependents` name the commit of the index
/// they were read from, so an absent index is visible rather than an empty list.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct ChangeImpact {
    /// The commit the change is taken from.
    pub base: String,
    /// The commit the change leads to.
    pub head: String,
    pub files: Vec<ChangedFile>,
    pub symbols: Vec<ChangedSymbol>,
    /// Extensions of changed files whose language has no outline: their symbols are not listed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_languages: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Files whose symbols could not be compared, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}
