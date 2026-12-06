//! `basemind code path` (#687): how one definition reaches another through the call edges the index
//! proves, as the shortest routes with the grade of each edge. When none exists, the answer names
//! where the chain dies: the calls the search could not follow (a name-only binding, a method call
//! on an unbound receiver, a symbol outside the index), those that would link the two sides first.
//! The search is bounded; a bound it hits is reported as `truncated_reason`.

use crate::engine::error::EngineError;
use crate::engine::timing::elapsed_us;
use crate::engine::types::path::{PathBoundary, PathNode, PathParams, PathResponse, PathRoute, PathUnreachable};
use crate::engine::workspace::Workspace;

use super::code_path_graph::WorkspaceGraph;
use super::code_path_search::{Search, search};
use super::explain::endpoint;

/// Routes listed when the caller passes no `routes`, and the most it may ask for.
const ROUTES_DEFAULT: u32 = 3;
const ROUTES_MAX: u32 = 10;
/// Calls a route may have when the caller passes no `max_depth`, and the most it may ask for.
const DEPTH_DEFAULT: u32 = 6;
const DEPTH_MAX: u32 = 12;
/// Unfollowed calls listed in an unreachable answer.
const BOUNDARIES_LISTED: usize = 20;

impl Workspace {
    /// `basemind code path`: the shortest call routes from one definition to another, or why there
    /// is none.
    pub fn code_path(&self, p: PathParams) -> Result<PathResponse, EngineError> {
        let started = std::time::Instant::now();
        let routes = bounded("routes", p.routes, ROUTES_DEFAULT, ROUTES_MAX)?;
        let max_depth = bounded("max_depth", p.max_depth, DEPTH_DEFAULT, DEPTH_MAX)?;
        let from = node(self, &p.from)?;
        let to = node(self, &p.to)?;
        let mut graph = WorkspaceGraph::new(self);
        let found = search(&mut graph, &from, &to, max_depth, routes as usize);
        let mut response = answer(from, to, found, graph.notes);
        response.notice = self.lifecycle_notice();
        response.elapsed_us = elapsed_us(started);
        Ok(response)
    }
}

/// `value` when it is within `1..=max`, `default` when absent.
fn bounded(name: &str, value: Option<u32>, default: u32, max: u32) -> Result<u32, EngineError> {
    let value = value.unwrap_or(default);
    if value == 0 || value > max {
        return Err(EngineError::invalid_argument(format!(
            "`code path`: `{name}` is 1 to {max}; pass `from` and `to` as a symbol name or `path:line`, with \
             optional `routes` (1 to {ROUTES_MAX}) and `max_depth` (1 to {DEPTH_MAX})"
        )));
    }
    Ok(value)
}

fn node(ws: &Workspace, target: &str) -> Result<PathNode, EngineError> {
    let (path, name, line) = endpoint(ws, target)?;
    Ok(PathNode { path, name, line })
}

/// The response for a finished search.
fn answer(from: PathNode, to: PathNode, found: Search, notes: Vec<String>) -> PathResponse {
    let routes: Vec<PathRoute> = found
        .routes
        .into_iter()
        .map(|steps| PathRoute {
            length: steps.len().saturating_sub(1),
            steps,
        })
        .collect();
    let unreachable = routes.is_empty().then(|| {
        let reason = if !found.boundaries.is_empty() {
            "boundary"
        } else if found.truncated.is_some() {
            "search_bound"
        } else {
            "closed"
        };
        let boundaries_total = found.boundaries.len();
        let boundaries: Vec<PathBoundary> = found.boundaries.into_iter().take(BOUNDARIES_LISTED).collect();
        PathUnreachable {
            reason: (reason).to_string(),
            reached_from: found.reached_from,
            reached_to: found.reached_to,
            boundaries,
            boundaries_total,
        }
    });
    PathResponse {
        from,
        to,
        reachable: !routes.is_empty(),
        routes,
        unreachable,
        truncated_reason: (found.truncated).map(str::to_string),
        examined: found.examined,
        notes,
        notice: None,
        elapsed_us: 0,
    }
}

#[cfg(test)]
#[path = "code_path_tests.rs"]
mod tests;
