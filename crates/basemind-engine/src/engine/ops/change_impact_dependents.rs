//! Who depends on each changed symbol, read from the index that holds the symbol's revision.
//!
//! A symbol present at the head revision reads the head index; a removed symbol reads the base
//! index. Each answer names the commit that index was scanned at. File content behind the index is
//! read from that commit's git objects through a [`RevSource`], never from the working tree, so a
//! dirty checkout changes neither the dependents nor the revision they name.
//!
//! The call sites come from the same `code_refs` callers query and the importers from the same
//! file-level import graph that `code impact` already uses; nothing walks callers or imports twice.

use ahash::AHashSet;

use crate::config::{PathRoles, Role};
use crate::engine::error::EngineError;
use crate::engine::files::IndexedFiles;
use crate::engine::import_graph::{Direction, Tiers, WalkLimits, import_graph};
use crate::engine::refs::calls::{index_for_refs, run_find_callers};
use crate::engine::rev_source::{ContentSource, RevSource, RevisionRead};
use crate::engine::types::change_impact::{ChangeImpact, DependentCaller, SymbolDependents};
use crate::engine::types::refs::{FindCallersParams, ResolutionFilter};
use crate::engine::workspace::{OpenOptions, Workspace};
use crate::path::RelPath;
use crate::store::{Store, view_name_for_rev};

use super::impact_calls::is_caller;

/// Changed symbols one answer reads dependents for; past it the rest are left without.
const SYMBOLS_MAX: usize = 500;
/// Call sites one symbol reports.
const CALLERS_MAX: usize = 200;
/// Name-scan hits one callers page reads: one past the cap, so a page that fills it is a real cut.
const CALLERS_PAGE: usize = CALLERS_MAX + 1;
/// Name-scan pages one symbol's caller list follows before it reports the list cut. A name whose
/// first page is all non-caller hits reaches its callers on a later page; the bound keeps a name
/// with far more non-caller than caller sites from paging without end.
const CALLERS_PAGES_MAX: usize = 8;
/// The resolutions that make a site a caller of the definition. A site resolved to another
/// definition, to a local binding, or to an external name is not one (`is_caller`).
const CALLER_RESOLUTIONS: &str = "same_file,imported,name_only,name_unique,path_match";
/// Direct importers one symbol reports.
const IMPORTERS_MAX: usize = 200;

/// The note a dirty work tree adds: dependents are read from the index, not from the checkout.
const DIRTY_NOTE: &str = "the working tree is dirty; dependents are read from the index at each symbol's revision, never from the \
     working tree";

/// The workspace an index was read through, and the commit that index holds.
struct SideIndex<'a> {
    workspace: IndexWorkspace<'a>,
    revision: String,
    certificate: Option<RevisionRead>,
    no_import_edges: bool,
}

impl SideIndex<'_> {
    fn verify(&self) -> Result<(), EngineError> {
        if let Some(certificate) = &self.certificate {
            certificate.verify(&self.workspace.get().store_read(), "code impact")?;
        }
        Ok(())
    }
}

/// The current workspace when its index already holds the revision, else one opened on a revision
/// view.
enum IndexWorkspace<'a> {
    Current(&'a Workspace),
    Revision(Box<Workspace>),
}

impl IndexWorkspace<'_> {
    fn get(&self) -> &Workspace {
        match self {
            Self::Current(workspace) => workspace,
            Self::Revision(workspace) => workspace,
        }
    }
}

/// Fill in `out.symbols[*].dependents`, and say in `out.notes` what could not be read.
pub(super) fn attach_dependents(ws: &Workspace, base: &str, head: &str, tiers: Tiers, out: &mut ChangeImpact) {
    if out.symbols.is_empty() {
        return;
    }
    let roles = PathRoles::from_scan(&ws.config.scan);
    let mut head_index: Option<Option<SideIndex<'_>>> = None;
    let mut base_index: Option<Option<SideIndex<'_>>> = None;
    let mut missing: AHashSet<&'static str> = AHashSet::new();
    let mut noted: AHashSet<String> = AHashSet::new();
    let mut listed = 0;
    for symbol in &mut out.symbols {
        let head_side = symbol.new_span.is_some();
        let (side, sha, path, line) = if head_side {
            (
                "head",
                head,
                symbol.path.clone(),
                symbol.new_span.map(|span| span.start),
            )
        } else {
            (
                "base",
                base,
                symbol.old_path.clone().unwrap_or_else(|| symbol.path.clone()),
                symbol.old_span.map(|span| span.start),
            )
        };
        let Some(line) = line else {
            continue;
        };
        if listed == SYMBOLS_MAX {
            out.notes
                .push(format!("dependents listed for the first {SYMBOLS_MAX} changed symbols"));
            break;
        }
        let index = if head_side {
            head_index.get_or_insert_with(|| resolve_index(ws, sha))
        } else {
            base_index.get_or_insert_with(|| resolve_index(ws, sha))
        };
        let Some(index) = index.as_mut() else {
            if missing.insert(side) {
                out.notes.push(format!(
                    "dependents of {side} symbols were not read: no index holds revision {sha}; run \
                     `basemind scan --rev {sha}` (or `Workspace::index_revision(\"{sha}\")` from an embedding host) \
                     and retry"
                ));
            }
            continue;
        };
        match dependents_of(index, &path, &symbol.name, &symbol.kind, line, tiers, &roles, side) {
            Ok((found, no_edges)) => {
                index.no_import_edges |= no_edges;
                symbol.dependents = Some(found);
            }
            Err(error) => {
                let note = format!("dependents of {} ({path}:{line}): {error}", symbol.name);
                if noted.insert(note.clone()) {
                    out.notes.push(note);
                }
            }
        }
        listed += 1;
    }
    let mut no_edges_noted = AHashSet::new();
    for (side, index) in [("head", head_index.flatten()), ("base", base_index.flatten())] {
        let Some(index) = index else {
            continue;
        };
        if let Err(error) = index.verify() {
            for symbol in &mut out.symbols {
                if symbol
                    .dependents
                    .as_ref()
                    .is_some_and(|dependents| dependents.side == side)
                {
                    symbol.dependents = None;
                }
            }
            out.notes
                .push(format!("dependents of {side} symbols were not returned: {error}"));
        } else if index.no_import_edges && no_edges_noted.insert(index.revision.clone()) {
            out.notes.push(format!(
                "importers of symbols at {} are not listed: that index holds call sites but no resolved \
                 import edges",
                index.revision
            ));
        }
    }
    if is_dirty(ws) && noted.insert(DIRTY_NOTE.to_string()) {
        out.notes.push(DIRTY_NOTE.to_string());
    }
}

/// The index holding `sha`: this workspace's own index when it holds that commit cleanly, else the
/// revision view `rev-<sha7>` when it holds it, else `None`.
fn resolve_index<'a>(ws: &'a Workspace, sha: &str) -> Option<SideIndex<'a>> {
    if let Ok(store) = ws.try_store_read()
        && let Some((commit, dirty)) = provenance_revision(&store)
        && commit == sha
        && !dirty
    {
        return Some(SideIndex {
            workspace: IndexWorkspace::Current(ws),
            revision: commit,
            certificate: RevisionRead::capture(&store, "code impact").ok()?,
            no_import_edges: false,
        });
    }
    let view = view_name_for_rev(short(sha));
    let store = Store::open_held_view(&ws.root, &view, ws.identity.clone()).ok()?;
    let (commit, _dirty) = provenance_revision(&store)?;
    if commit != sha {
        return None;
    }
    let certificate = RevisionRead::capture(&store, "code impact").ok()?;
    let workspace = Workspace::new(
        store,
        ws.root.clone(),
        ws.config.clone(),
        ws.repo.clone(),
        ws.git_cache.clone(),
        None,
        OpenOptions {
            read_only: true,
            lazy_cache: true,
            ..OpenOptions::default()
        },
    );
    Some(SideIndex {
        workspace: IndexWorkspace::Revision(Box::new(workspace)),
        revision: commit,
        certificate,
        no_import_edges: false,
    })
}

/// The commit an index holds and whether the work tree differed from it at scan time.
fn provenance_revision(store: &Store) -> Option<(String, bool)> {
    if store.view.starts_with("rev-") {
        return crate::scanner_source::certified_view_revision(store)
            .ok()?
            .map(|revision| (revision.to_owned(), false));
    }
    let revision = store.index.provenance.as_ref()?.revision.as_ref()?;
    Some((revision.commit.clone()?, revision.dirty))
}

fn short(sha: &str) -> &str {
    &sha[..7.min(sha.len())]
}

fn is_dirty(ws: &Workspace) -> bool {
    let Some(repo) = ws.repo.as_deref() else {
        return false;
    };
    // The status cache is the watcher's: an edit the watcher has not seen yet still makes the work
    // tree dirty now, and the note has to say so.
    repo.invalidate_status();
    crate::index_provenance::working_tree_revision(repo).is_some_and(|revision| revision.dirty)
}

/// The call sites and importers of one symbol in the revision `ws`' index holds.
#[allow(
    clippy::too_many_arguments,
    reason = "one symbol's place, its revision and its classifiers"
)]
fn dependents_of(
    index: &SideIndex<'_>,
    path: &RelPath,
    name: &str,
    kind: &str,
    line: u32,
    tiers: Tiers,
    roles: &PathRoles,
    side: &'static str,
) -> Result<(SymbolDependents, bool), EngineError> {
    index.verify()?;
    let ws = index.workspace.get();
    let (mut callers, scanned_more) = callers_of(ws, path, name, kind, line, &index.revision)?;

    callers.sort_unstable_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    callers.dedup();
    let callers_truncated = scanned_more || callers.len() > CALLERS_MAX;
    callers.truncate(CALLERS_MAX);

    let (mut importers, importers_truncated, no_edges) = importers_of(ws, path, tiers);
    let importers_truncated = importers_truncated || importers.len() > IMPORTERS_MAX;
    importers.truncate(IMPORTERS_MAX);

    let is_test = |path: &RelPath| path.as_str().is_some_and(|path| roles.has(path, Role::Test));
    let mut tests: Vec<RelPath> = callers
        .iter()
        .map(|caller| caller.path.clone())
        .chain(importers.iter().cloned())
        .filter(is_test)
        .collect();
    tests.sort_unstable();
    tests.dedup();

    index.verify()?;
    Ok((
        SymbolDependents {
            side: (side).to_string(),
            revision: index.revision.clone(),
            callers,
            importers,
            tests,
            truncated: callers_truncated || importers_truncated,
        },
        no_edges,
    ))
}

/// The call sites of the definition `name` at `path:line`, as `code_refs` callers lists them, and
/// whether the name scan had more hits after the last page read. A page holds the name scan's hits,
/// which include sites that resolve to another definition, so the caller set is only complete when
/// the scan ran out; paging past a page of non-caller hits is what keeps a caller from being
/// silently dropped. `CALLERS_MAX` caps the rows, `CALLERS_PAGES_MAX` the work.
fn callers_of(
    ws: &Workspace,
    path: &RelPath,
    name: &str,
    kind: &str,
    line: u32,
    revision: &str,
) -> Result<(Vec<DependentCaller>, bool), EngineError> {
    let store = ws.store_read();
    let index = index_for_refs(&store)?;
    let source = ws.repo.as_ref().map(|repo| {
        ContentSource::Rev(RevSource::new(
            repo.clone(),
            revision.to_string(),
            ws.config.scan.max_file_bytes,
        ))
    });
    let files = IndexedFiles::of(ws).at_content(source.as_ref());
    let cache = ws.cache.load_full();
    let filter = ResolutionFilter::parse(CALLER_RESOLUTIONS)
        .map_err(|problem| EngineError::internal(format!("the caller resolution filter: {problem}")))?;
    let mut callers: Vec<DependentCaller> = Vec::new();
    let mut seen: AHashSet<(RelPath, u32)> = AHashSet::new();
    let mut cursor = None;
    let mut pages = 0;
    let more;
    loop {
        let params = FindCallersParams {
            path: path.clone(),
            name: name.to_string(),
            substring: false,
            kind: Some(kind.to_string()),
            line: Some(line),
            limit: Some(CALLERS_PAGE as u32),
            max_tokens: None,
            cursor,
            resolution: Some(filter),
            scope: None,
        };
        let page = run_find_callers(&store, &*index, files, &cache, params, || None)?;
        for hit in page.hits.into_iter().filter(|hit| is_caller(hit.resolution)) {
            if seen.insert((hit.path.clone(), hit.line)) {
                callers.push(DependentCaller {
                    path: hit.path,
                    line: hit.line,
                });
            }
        }
        pages += 1;
        if callers.len() > CALLERS_MAX {
            more = true;
            break;
        }
        let Some(next) = page.next_cursor else {
            more = page.truncated;
            break;
        };
        if pages >= CALLERS_PAGES_MAX {
            more = true;
            break;
        }
        cursor = Some(next);
    }
    Ok((callers, more))
}

/// The files importing the file defining the symbol, one hop away in the index's import graph, and
/// whether that index holds no resolved edge at all (a revision view is scanned without the resolve
/// pass).
fn importers_of(ws: &Workspace, path: &RelPath, tiers: Tiers) -> (Vec<RelPath>, bool, bool) {
    let Ok(graph) = import_graph(ws) else {
        return (Vec::new(), false, false);
    };
    let coverage = graph.coverage();
    let no_edges =
        coverage.any_resolvable() && coverage.languages.iter().map(|language| language.edges).sum::<u32>() == 0;
    let Some(node) = graph.node(&path.to_str_lossy()) else {
        return (Vec::new(), false, no_edges);
    };
    let walk = graph.walk(&[node], Direction::Importers, WalkLimits::new(Some(1)), tiers);
    let mut paths: Vec<RelPath> = walk.reached.iter().map(|hit| graph.path(hit.node).clone()).collect();
    paths.sort_unstable();
    paths.dedup();
    (paths, walk.truncated.is_some(), no_edges)
}
