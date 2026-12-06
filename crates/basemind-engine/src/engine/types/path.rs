//! Request and answer of `basemind code path` (#687). CLI-only (ADR-0047 decision 1): these types
//! never reach `tools/list`, so their docs are for the reader of the code, not an agent's schema.

use serde::{Deserialize, Serialize};

use super::LifecycleNotice;
use crate::path::RelPath;

/// `basemind code path`: how one definition reaches another through resolved call edges.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PathParams {
    /// The definition the route starts at: a symbol name (`name`, `Type::name`) or `path:line`.
    pub from: String,
    /// The definition the route ends at, spelled as `from`.
    pub to: String,
    /// Routes listed, 1 to 10 (default 3): up to this many of the shortest length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routes: Option<u32>,
    /// Calls a route may have at most, 1 to 12 (default 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
}

/// A definition on a route: its file, name and 1-based first line.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct PathNode {
    pub path: RelPath,
    pub name: String,
    pub line: u32,
}

/// One definition of a route and how the call into it was established.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct PathStep {
    #[serde(flatten)]
    pub node: PathNode,
    /// The grade of the call edge from the previous step (`same_file` or `imported`); absent on the
    /// first step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

/// One route, from `from` to `to`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct PathRoute {
    /// Calls on the route.
    pub length: usize,
    pub steps: Vec<PathStep>,
}

/// A call the search could not follow, where a chain may die.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct PathBoundary {
    /// `from` when the call is made by a definition reached from `from`; `to` when it is a call
    /// into a definition that reaches `to`.
    pub side: String,
    /// `name_only` (the call matches a definition by name alone), `dynamic_dispatch` (a method
    /// call whose receiver the resolver did not bind) or `external` (no indexed definition of the
    /// name).
    pub kind: String,
    /// The reached definition the call is made from (`from` side) or into (`to` side).
    pub at: PathNode,
    /// The unfollowed callee (`from` side) or caller (`to` side).
    pub name: String,
    /// The call site, when the index records it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<PathSite>,
    /// Whether the other side holds a definition of this name: following the call would very
    /// likely close the route.
    pub links: bool,
}

/// A call site.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct PathSite {
    pub path: RelPath,
    pub line: u32,
}

/// Why no route was found, from what the search reached.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct PathUnreachable {
    /// `boundary` (unfollowed calls exist; they are listed), `closed` (every reached definition's
    /// calls were followed and none leads across), or `search_bound` (the search stopped first).
    pub reason: String,
    /// Definitions reached from `from`, itself included.
    pub reached_from: usize,
    /// Definitions that reach `to`, itself included.
    pub reached_to: usize,
    /// Unfollowed calls, the ones that link the two sides first. At most the display cap of them; `boundaries_total` counts them before the cap.
    pub boundaries: Vec<PathBoundary>,
    pub boundaries_total: usize,
}

/// The answer of `basemind code path`.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct PathResponse {
    pub from: PathNode,
    pub to: PathNode,
    pub reachable: bool,
    /// The shortest routes, up to `routes` of them; empty when none was found.
    pub routes: Vec<PathRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreachable: Option<PathUnreachable>,
    /// The search stopped at a bound, so a missing route or a missing shorter one is not proven:
    /// `depth` (`max_depth` calls) or `scan_cap` (definitions examined) or `limit` (a definition has
    /// more call sites than were read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// Definitions whose calls or callers were read.
    pub examined: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
    pub elapsed_us: u64,
}
