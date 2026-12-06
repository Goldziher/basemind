//! Requests and answers of the read-only change checks `basemind code safe-delete`,
//! `basemind code rename-plan` and `basemind code signature-check`. Both are CLI-only (ADR-0047 decision 1) and write nothing: they
//! read the call sites `code impact` finds and sort them by what a change would do to each.

use serde::{Deserialize, Serialize};

use super::LifecycleNotice;
use super::graph::ImpactDefinition;
use crate::path::RelPath;

/// `basemind code safe-delete`: what deleting a symbol would break.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SafeDeleteParams {
    /// The symbol name: every indexed definition of it is checked.
    pub symbol: String,
}

/// `basemind code rename-plan`: the edits a rename needs.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RenamePlanParams {
    /// The symbol name to rename.
    pub symbol: String,
    /// The name it would take.
    pub new_name: String,
}

/// One call site of the symbol.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct ChangeSite {
    pub path: RelPath,
    /// 1-based line of the call site.
    pub line: u32,
    /// The callable holding the site; absent at module level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// How the site was established: `same_file`, `imported`, `path_match` or `name_only`.
    pub resolution: String,
}

/// How safe a deletion is, judged from the indexed call sites.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteVerdict {
    /// Every definition was found, and nothing proven calls it.
    Safe,
    /// A proven call site in production code, tests or another root would break.
    Unsafe,
    /// Nothing proven calls it, yet the answer cannot be trusted: name-only matches, a cut list,
    /// or an index that is stale or not ready.
    Unverified,
}

/// The answer of `basemind code safe-delete`.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct SafeDeleteResponse {
    pub symbol: String,
    pub verdict: DeleteVerdict,
    /// The definitions the deletion removes.
    pub definitions: Vec<ImpactDefinition>,
    /// Proven call sites in production and configuration code.
    pub callers: Vec<ChangeSite>,
    /// Proven call sites in tests and their fixtures.
    pub test_callers: Vec<ChangeSite>,
    /// Proven call sites in code from another root (vendored or indexed from outside the root).
    pub other_root_callers: Vec<ChangeSite>,
    /// Sites that only share the name: reported, never counted as breakage.
    pub unverified: Vec<ChangeSite>,
    /// `limit` or `scan_cap` when more call sites exist than were read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// What the analysis could not see that bears on this answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
    pub elapsed_us: u64,
}

/// What a rename edit changes.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EditRole {
    Definition,
    Call,
}

/// One edit of a rename plan.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct RenameEdit {
    pub path: RelPath,
    /// 1-based line to edit.
    pub line: u32,
    pub role: EditRole,
    /// How the site was established: `definition`, or a call site's resolution.
    pub resolution: String,
}

/// The answer of `basemind code rename-plan`: an edit list, never applied.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct RenamePlanResponse {
    pub symbol: String,
    pub new_name: String,
    /// The definitions and the proven call sites, by path then line.
    pub edits: Vec<RenameEdit>,
    /// Sites that only share the name: check each by hand before editing.
    pub unverified: Vec<ChangeSite>,
    /// Definitions of `new_name` already in a file the rename touches.
    pub collisions: Vec<ImpactDefinition>,
    /// No unverified site, no cut list, no notice: the edit list is the whole rename.
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
    pub elapsed_us: u64,
}

/// `basemind code signature-check`: what a new signature would break.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SignatureCheckParams {
    /// The symbol name: every indexed definition of it is compared with the new signature.
    pub symbol: String,
    /// The signature the symbol would take, as written at its definition (`fn f(a: u32) -> bool`).
    pub new_signature: String,
}

/// How a signature change fares against the indexed call sites.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureVerdict {
    /// Every definition already has this signature: nothing changes.
    Unchanged,
    /// The signature differs and a proven call site would have to change.
    Breaking,
    /// The signature differs and no call site is proven or suspected.
    NoCallers,
    /// Nothing proven breaks, yet the answer cannot be trusted: name-only sites, a cut list, a
    /// definition whose signature is not indexed, or an index that is stale or not ready.
    Unverified,
}

/// One definition compared with the new signature.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct SignatureDefinition {
    pub path: RelPath,
    /// 1-based line the definition starts on.
    pub line: u32,
    pub kind: String,
    /// The indexed signature; absent when the outline records none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// The indexed signature differs from the new one (whitespace aside).
    pub changed: bool,
}

/// The answer of `basemind code signature-check`.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct SignatureCheckResponse {
    pub symbol: String,
    pub new_signature: String,
    pub verdict: SignatureVerdict,
    pub definitions: Vec<SignatureDefinition>,
    /// Proven call sites in production and configuration code that a changed signature breaks.
    pub callers: Vec<ChangeSite>,
    /// Proven call sites in tests and their fixtures.
    pub test_callers: Vec<ChangeSite>,
    /// Proven call sites in code from another root.
    pub other_root_callers: Vec<ChangeSite>,
    /// Sites that only share the name: reported, never counted as breakage.
    pub unverified: Vec<ChangeSite>,
    /// `limit` or `scan_cap` when more call sites exist than were read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
    pub elapsed_us: u64,
}
