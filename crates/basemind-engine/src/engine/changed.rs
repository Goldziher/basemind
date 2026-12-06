//! The `changed` argument of `code_grep`, `code_symbols`, `code_refs` (call sites), `find_files` and
//! `code_search` (#122): a [`ChangeSpec`] resolved to the files it touches, which each op applies as
//! one more path predicate.
//!
//! The scope is resolved before an op takes the map cache or the store lock, because the importer
//! expansion builds the import graph under the store read lock. A `+importers` suffix adds the files
//! importing a changed file directly (depth 1, runtime imports: `Tiers::RUNTIME`); a changed file
//! in a language no resolver reads gets no importers, and the scope lists those languages
//! ([`ChangeScope::importers_unknown`]) so that an answer says "not known" instead of "none".

use super::EngineError;
use super::import_graph::{ImportGraph, Tiers, import_graph};
use super::scope::{ChangeScope, ChangeSpec, change_scope};
use super::workspace::Workspace;
use crate::path::RelPath;

/// The scope `changed` names for `tool`, or `None` when the caller passed none. An unknown revision,
/// a malformed value, a workspace that is not a repository's root, and `+importers` where no indexed
/// language has a resolver are each refused with the fix.
pub(crate) fn resolve(ws: &Workspace, tool: &str, changed: Option<&str>) -> Result<Option<ChangeScope>, EngineError> {
    let Some(changed) = changed else {
        return Ok(None);
    };
    let named = |error: EngineError| match error {
        EngineError::InvalidArgument(message) => {
            EngineError::invalid_argument(format!("`{tool}`: `changed`: {message}"))
        }
        other => other,
    };
    let spec = ChangeSpec::parse(changed).map_err(named)?;
    let repo = ws
        .repo
        .as_ref()
        .filter(|repo| repo.origin_is_workdir())
        .ok_or_else(|| {
            EngineError::invalid_argument(format!(
                "`{tool}`: `changed` needs the workspace to be the root of a git repository; drop `changed` to \
             search every file."
            ))
        })?;
    let mut scope = change_scope(repo, &spec.base).map_err(named)?;
    if spec.importers && !scope.is_empty() {
        let graph = import_graph(ws)?;
        let unknown = languages_without_resolver(ws, &graph, &scope);
        let importers: Vec<RelPath> = scope
            .paths()
            .iter()
            .filter_map(|path| graph.node(path.as_str()?))
            .flat_map(|node| graph.importers(node, Tiers::RUNTIME))
            .map(|edge| graph.path(edge.node).clone())
            .collect();
        scope.extend(importers);
        scope.set_importers_unknown(unknown);
    }
    Ok(Some(scope))
}

/// The languages of the changed files whose imports the graph cannot see, sorted: those with no
/// resolver and those whose files carry no import row.
fn languages_without_resolver(ws: &Workspace, graph: &ImportGraph, scope: &ChangeScope) -> Vec<String> {
    let store = ws.store_read();
    let coverage = graph.coverage();
    let resolved: std::collections::BTreeSet<&str> = coverage
        .languages
        .iter()
        .filter(|language| language.resolver)
        .map(|language| language.language.as_str())
        .collect();
    let no_imports: std::collections::BTreeSet<&str> = coverage.no_imports().collect();
    scope
        .paths()
        .iter()
        .filter_map(|path| changed_language(&store, path))
        .filter(|language| !resolved.contains(language.as_str()) || no_imports.contains(language.as_str()))
        .collect::<std::collections::BTreeSet<String>>()
        .into_iter()
        .collect()
}

/// The language of the changed `path`: the index's record when it holds the file, else the language
/// its name resolves to, so a staged-deleted or untracked file is still reported when its language
/// has no resolver. `None` for a path no grammar reads.
fn changed_language(store: &crate::store::Store, path: &RelPath) -> Option<String> {
    store
        .lookup(path)
        .map(|entry| entry.language.clone())
        .or_else(|| language_from_name(path))
}

/// The language `path`'s name resolves to, as the scanner would index it.
fn language_from_name(path: &RelPath) -> Option<String> {
    crate::lang::detect(std::path::Path::new(path.as_str()?)).map(str::to_string)
}

/// Whether `path` passes the scope: every path does when there is none.
pub(crate) fn admits(scope: Option<&ChangeScope>, path: &RelPath) -> bool {
    scope.is_none_or(|scope| scope.contains(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_missing_from_the_index_gets_the_language_of_its_name() {
        assert_eq!(
            language_from_name(&RelPath::from("src/new.rs")).as_deref(),
            Some("rust")
        );
        assert_eq!(language_from_name(&RelPath::from("notes.no-such-extension")), None);
    }
}
