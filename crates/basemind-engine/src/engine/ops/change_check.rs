//! `basemind code safe-delete` and `basemind code rename-plan`: read-only checks of what changing a
//! symbol breaks, built on the call sites `code impact` finds. Nothing is written. A site proven by
//! the resolution facts is breakage; a site that only shares the name is listed as unverified, and
//! an answer is never `safe` or `complete` while the index is stale, pending or cut short.

use crate::config::PathRoles;
use crate::engine::error::EngineError;
use crate::engine::timing::elapsed_us;
use crate::engine::types::change::{
    ChangeSite, DeleteVerdict, EditRole, RenameEdit, RenamePlanParams, RenamePlanResponse, SafeDeleteParams,
    SafeDeleteResponse,
};
use crate::engine::types::graph::{ImpactBucket, ImpactCaller, ImpactDefinition, ImpactParams, ImpactResponse};
use crate::engine::workspace::Workspace;

use super::graph_report::PROBES_INCOMPLETE;
use super::impact_order::bucket_of;

/// The `resolution` of a rename edit at a definition.
const DEFINITION: &str = "definition";

/// The `resolution` of a call site found through an import, whose `use` line is not an edit.
const IMPORTED: &str = "imported";

/// The note of a plan that reaches a caller through an import: the import declaration also names the
/// symbol, and the plan lists call sites only.
const IMPORTS_NOT_LISTED: &str = "import declarations of the symbol are not in the edit list: update them by hand";

/// The direct call sites of a symbol, sorted by what a change would do to each.
#[derive(Debug, Default)]
pub(super) struct Sites {
    pub(super) production: Vec<ChangeSite>,
    pub(super) tests: Vec<ChangeSite>,
    pub(super) other_roots: Vec<ChangeSite>,
    pub(super) unverified: Vec<ChangeSite>,
}

impl Sites {
    pub(super) fn proven_count(&self) -> usize {
        self.production.len() + self.tests.len() + self.other_roots.len()
    }
}

fn site(caller: &ImpactCaller) -> ChangeSite {
    ChangeSite {
        path: caller.path.clone(),
        line: caller.line,
        symbol: caller.symbol.clone(),
        resolution: caller.resolution.clone(),
    }
}

/// Sort the direct callers: proven ones by the bucket of their file, the rest as unverified.
pub(super) fn sort_sites(callers: &[ImpactCaller], roles: &PathRoles) -> Sites {
    let mut sites = Sites::default();
    for caller in callers.iter().filter(|caller| caller.depth == 1) {
        let row = site(caller);
        if !caller.proven {
            sites.unverified.push(row);
            continue;
        }
        match bucket_of(&caller.path, roles) {
            ImpactBucket::Test => sites.tests.push(row),
            ImpactBucket::External => sites.other_roots.push(row),
            ImpactBucket::Prod | ImpactBucket::Config => sites.production.push(row),
        }
    }
    sites
}

/// Why the call-site list stops short of every site, when it does. A cut past the depth read is
/// no cut: only direct callers matter to a delete or a rename.
pub(super) fn cut_short(response: &ImpactResponse) -> Option<&str> {
    response
        .callers_truncated_reason
        .as_deref()
        .filter(|reason| *reason != "depth")
}

/// Whether the answer can be trusted as the whole truth: no cut, no lifecycle notice, no pending
/// resolve pass.
pub(super) fn trustworthy(response: &ImpactResponse) -> bool {
    cut_short(response).is_none()
        && response.notice.is_none()
        && !response.notes.iter().any(|note| note == PROBES_INCOMPLETE)
}

fn verdict(sites: &Sites, trusted: bool) -> DeleteVerdict {
    if sites.proven_count() > 0 {
        DeleteVerdict::Unsafe
    } else if trusted && sites.unverified.is_empty() {
        DeleteVerdict::Safe
    } else {
        DeleteVerdict::Unverified
    }
}

fn delete_answer(symbol: String, response: ImpactResponse, roles: &PathRoles, elapsed: u64) -> SafeDeleteResponse {
    let sites = sort_sites(&response.callers, roles);
    SafeDeleteResponse {
        symbol,
        verdict: verdict(&sites, trustworthy(&response)),
        truncated_reason: (cut_short(&response)).map(str::to_string),
        definitions: response.definitions,
        callers: sites.production,
        test_callers: sites.tests,
        other_root_callers: sites.other_roots,
        unverified: sites.unverified,
        notes: response.notes,
        notice: response.notice,
        elapsed_us: elapsed,
    }
}

/// A rename's edit list: the definitions, then the proven call sites, by path then line.
fn edits_of(response: &ImpactResponse, sites: &Sites) -> Vec<RenameEdit> {
    let definitions = response.definitions.iter().map(|definition| RenameEdit {
        path: definition.path.clone(),
        line: definition.line,
        role: EditRole::Definition,
        resolution: (DEFINITION).to_string(),
    });
    let calls = sites
        .production
        .iter()
        .chain(&sites.tests)
        .chain(&sites.other_roots)
        .map(|row| RenameEdit {
            path: row.path.clone(),
            line: row.line,
            role: EditRole::Call,
            resolution: row.resolution.clone(),
        });
    let mut edits: Vec<RenameEdit> = definitions.chain(calls).collect();
    edits.sort_by(|a, b| (&a.path, a.line, a.role as u8).cmp(&(&b.path, b.line, b.role as u8)));
    edits.dedup();
    edits
}

/// Whether an edit is a call found through an import: its import declaration is not an edit.
fn reaches_through_imports(edits: &[RenameEdit]) -> bool {
    edits.iter().any(|edit| edit.resolution == IMPORTED)
}

/// Whether `name` can name a symbol: non-empty, with letters, digits, `_` or `$` only.
fn is_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

impl Workspace {
    /// The direct callers of `symbol`, graded, and its definitions: `code impact` at one hop.
    pub(super) fn direct_callers(&self, symbol: &str) -> Result<ImpactResponse, EngineError> {
        self.code_impact(ImpactParams {
            symbol: Some(symbol.to_string()),
            depth: Some(1),
            ..ImpactParams::default()
        })
    }

    /// The definitions of `new_name` in a file the edits touch. A name nothing defines or calls has
    /// none; any other failure of the lookup is the caller's, so no plan is answered without it.
    fn collisions_in(&self, edits: &[RenameEdit], new_name: &str) -> Result<Vec<ImpactDefinition>, EngineError> {
        let touched: std::collections::HashSet<_> = edits.iter().map(|edit| &edit.path).collect();
        match self.direct_callers(new_name) {
            Ok(existing) => Ok(existing
                .definitions
                .into_iter()
                .filter(|definition| touched.contains(&definition.path))
                .collect()),
            Err(EngineError::InvalidArgument(_)) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    /// `basemind code safe-delete`: what deleting every indexed definition of a symbol would break.
    pub fn code_safe_delete(&self, p: SafeDeleteParams) -> Result<SafeDeleteResponse, EngineError> {
        let started = std::time::Instant::now();
        let response = self.direct_callers(&p.symbol)?;
        Ok(delete_answer(
            p.symbol,
            response,
            &PathRoles::from_scan(&self.config.scan),
            elapsed_us(started),
        ))
    }

    /// `basemind code rename-plan`: the edits renaming a symbol needs, from its definitions and
    /// proven call sites. Nothing is applied.
    pub fn code_rename_plan(&self, p: RenamePlanParams) -> Result<RenamePlanResponse, EngineError> {
        let started = std::time::Instant::now();
        if !is_name(&p.new_name) {
            return Err(EngineError::invalid_argument(format!(
                "`code rename-plan`: `{}` is not a symbol name; use letters, digits, `_` and `$`",
                p.new_name
            )));
        }
        if p.new_name == p.symbol {
            return Err(EngineError::invalid_argument(
                "`code rename-plan`: the new name equals the old one",
            ));
        }
        let response = self.direct_callers(&p.symbol)?;
        let sites = sort_sites(&response.callers, &PathRoles::from_scan(&self.config.scan));
        let edits = edits_of(&response, &sites);
        let collisions = self.collisions_in(&edits, &p.new_name)?;
        let imports_unlisted = reaches_through_imports(&edits);
        let complete = trustworthy(&response) && sites.unverified.is_empty() && !imports_unlisted;
        let truncated_reason = cut_short(&response).map(str::to_string);
        let mut notes = response.notes;
        if imports_unlisted {
            notes.push(IMPORTS_NOT_LISTED.to_string());
        }
        Ok(RenamePlanResponse {
            complete,
            edits,
            truncated_reason,
            unverified: sites.unverified,
            collisions,
            symbol: p.symbol,
            new_name: p.new_name,
            notes,
            notice: response.notice,
            elapsed_us: elapsed_us(started),
        })
    }
}

#[cfg(test)]
#[path = "change_check_tests.rs"]
mod tests;
