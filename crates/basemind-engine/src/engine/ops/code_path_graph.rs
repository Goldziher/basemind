//! The call graph `code path` (#687) walks, read from the index: a definition's callees from the
//! resolution facts and its callers from `code_refs`. An edge is followed only when the index proves
//! the binding (`same_file` or `imported`); every other call is handed back as unfollowed, with the
//! kind of boundary it is.

use std::collections::BTreeMap;

use crate::engine::types::path::{PathNode, PathSite};
use crate::engine::types::refs::Resolution;
use crate::engine::workspace::Workspace;
use crate::extract::SymbolKind;

use super::code_path_search::{CallGraph, Edge, Expansion, Unfollowed};
use super::explain::{callable_at_byte, callees_of, callers_page, holding_callable, kinds_named};

/// Call sites read per definition when its callers are listed.
const PAGE_LIMIT: usize = 200;

/// The call graph of one workspace, with what could not be read along the way.
pub(super) struct WorkspaceGraph<'a> {
    ws: &'a Workspace,
    /// The boundary kind of an unproven call, by the callee's name.
    kinds: BTreeMap<String, &'static str>,
    pub(super) notes: Vec<String>,
}

impl<'a> WorkspaceGraph<'a> {
    pub(super) fn new(ws: &'a Workspace) -> Self {
        Self {
            ws,
            kinds: BTreeMap::new(),
            notes: Vec::new(),
        }
    }

    fn note(&mut self, note: String) {
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    /// The boundary an unproven call to `name` is: `external` when the index defines no `name` (and
    /// `external_possible`), `dynamic_dispatch` when every definition of it is a method, else
    /// `name_only`.
    fn unproven_kind(&mut self, name: &str, external_possible: bool) -> &'static str {
        let ws = self.ws;
        let kind = *self.kinds.entry(name.to_string()).or_insert_with(|| {
            let kinds = kinds_named(ws, name);
            if kinds.is_empty() {
                "external"
            } else if kinds.iter().all(|kind| *kind == SymbolKind::Method) {
                "dynamic_dispatch"
            } else {
                "name_only"
            }
        });
        if kind == "external" && !external_possible {
            "name_only"
        } else {
            kind
        }
    }
}

impl CallGraph for WorkspaceGraph<'_> {
    fn callees(&mut self, node: &PathNode) -> Expansion {
        let mut expansion = Expansion::default();
        let callees = match callees_of(self.ws, &node.path, &node.name, node.line) {
            Ok(callees) => callees,
            Err(reason) => {
                self.note(format!("calls of `{}` ({}:{}): {reason}", node.name, node.path, node.line));
                return expansion;
            }
        };
        for callee in callees {
            match (callee.definition, callee.at) {
                (Some(file), Some(at)) => {
                    if let Some((name, line)) = callable_at_byte(self.ws, &file, at) {
                        let grade = if file == node.path { "same_file" } else { "imported" };
                        expansion.edges.push(Edge {
                            node: PathNode {
                                path: file,
                                name,
                                line,
                            },
                            grade,
                        });
                    }
                }
                _ => {
                    let kind = self.unproven_kind(&callee.name, true);
                    expansion.unfollowed.push(Unfollowed {
                        kind,
                        name: callee.name,
                        site: None,
                    });
                }
            }
        }
        expansion
    }

    fn callers(&mut self, node: &PathNode) -> Expansion {
        let mut expansion = Expansion::default();
        let page = match callers_page(self.ws, &node.path, &node.name, node.line, PAGE_LIMIT, None) {
            Ok(page) => page,
            Err(error) => {
                self.note(format!("callers of `{}` ({}:{}): {error}", node.name, node.path, node.line));
                return expansion;
            }
        };
        if let Some(reason) = &page.resolution_note {
            self.note(format!("callers of `{}`: {reason}", node.name));
        }
        expansion.incomplete = page.next_cursor.is_some() || page.truncated || page.budgeted;
        for hit in page.hits {
            let holder = holding_callable(self.ws, &hit.path, hit.line);
            match (hit.resolution, holder) {
                (Resolution::SameFile | Resolution::Imported, Some((name, line))) => expansion.edges.push(Edge {
                    node: PathNode {
                        path: hit.path,
                        name,
                        line,
                    },
                    grade: hit.resolution.as_str(),
                }),
                (Resolution::NameOnly | Resolution::PathMatch, holder) => {
                    let kind = self.unproven_kind(&node.name, false);
                    expansion.unfollowed.push(Unfollowed {
                        kind,
                        name: holder.map_or_else(|| hit.path.to_string(), |(name, _)| name),
                        site: Some(PathSite {
                            path: hit.path,
                            line: hit.line,
                        }),
                    });
                }
                _ => {}
            }
        }
        expansion
    }
}
