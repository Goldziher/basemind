//! Arguments and answer of `basemind code context` (#681): the working set for a task, packed under
//! a token budget. A CLI-only command (ADR-0047 decision 1), so these types are no tool schema.

use serde::{Deserialize, Serialize};

use super::LifecycleNotice;
use crate::path::RelPath;

/// Arguments of `code context`.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TaskContextParams {
    /// The task, in plain words: what the code to find does or what is to be changed. May be empty
    /// when `symbol` names the entry point.
    #[serde(default)]
    pub task: String,
    /// The name of a definition to seed the pack with, in place of the search: the definitions of
    /// that exact name become the seeds, so a caller who knows the entry point skips the search step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// Prefix, or a glob when it has `*`, that narrows the search for seeds, e.g. `src/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Token budget of the whole pack (default 6000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<u32>,
    /// Report what the pack would cost and which fidelity each item would get, without reading any
    /// body or signature.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimate: bool,
    /// The `etag` of a pack already held: when the pack is unchanged the answer is `unchanged` with
    /// no items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_none_match: Option<String>,
}

/// How much of an item the pack carries. Ordered from the least to the most.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fidelity {
    /// Where the definition is.
    Pointer,
    /// The declaration line.
    Signature,
    /// The definition's source, cut at 200 lines.
    Body,
}

/// Why an item is in the pack.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// A hit of the task's search.
    Seed,
    /// A call site of a seed, as the definition holding it.
    Caller,
    /// A definition a seed calls.
    Callee,
}

/// One definition of the working set.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct ContextItem {
    pub path: RelPath,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub symbol: String,
    /// 1-based first line; 0 for a callee, whose file is known but not its line.
    pub line: u32,
    pub role: Role,
    pub fidelity: Fidelity,
    /// How the call site that brought a caller in was resolved (`code_refs` grades).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    /// The signature or body, per `fidelity`; absent for a pointer and in an `estimate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// The working set of a task.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct TaskContextResponse {
    pub task: String,
    /// Hash of the pack's items; pass it back as `if_none_match`. Absent while the index is not
    /// settled, so an incomplete pack is never reported unchanged, and in an `estimate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// `if_none_match` matched: the pack the caller holds is current, and `items` is empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
    /// The sizes are estimates: nothing was read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimate: bool,
    /// What the pack was built from and what it holds.
    pub coverage: String,
    /// Estimated tokens of the items.
    pub tokens: u64,
    /// The budget the pack was packed to.
    pub token_budget: u32,
    /// An item got less fidelity than it ranked for, or was left out, to stay in the budget.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// `token_budget` whenever `truncated` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// Items left out of the pack to stay in the budget.
    #[serde(default, skip_serializing_if = "super::is_zero")]
    pub omitted: usize,
    pub items: Vec<ContextItem>,
    /// What a step could not see: a lane that did not run, a caller list or a body that could not
    /// be read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
    pub elapsed_us: u64,
}
