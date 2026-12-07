//! `basemind code signature-check`: what giving a symbol a new signature breaks. Each indexed
//! definition's signature is compared with the proposed one; when they differ, the proven direct
//! call sites are the breakage and name-only sites are listed as unverified, never as breakage.
//! Nothing is written, and the answer is never clean while the index is stale, pending or cut short.

use crate::config::PathRoles;
use crate::engine::error::EngineError;
use crate::engine::freshness;
use crate::engine::timing::elapsed_us;
use crate::engine::types::change::{
    SignatureCheckParams, SignatureCheckResponse, SignatureDefinition, SignatureVerdict,
};
use crate::engine::types::graph::{ImpactDefinition, ImpactResponse};
use crate::engine::workspace::Workspace;

use super::change_check::{Sites, cut_short, sort_sites, trustworthy};

/// Characters a signature reads the same with or without a space beside them.
const TIGHT: &[char] = &['(', ')', ',', ':', '<', '>', '[', ']', '&', '*', ';'];

/// `signature` with every whitespace run folded to one space and the spaces beside punctuation
/// dropped, so a reformatted signature compares equal.
fn normalize(signature: &str) -> String {
    let folded = signature.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::with_capacity(folded.len());
    let mut chars = folded.chars().peekable();
    while let Some(c) = chars.next() {
        let next_tight = chars.peek().is_some_and(|n| TIGHT.contains(n));
        let prev_tight = out.chars().last().is_some_and(|p| TIGHT.contains(&p));
        if c == ' ' && (next_tight || prev_tight) {
            continue;
        }
        out.push(c);
    }
    out
}

/// Whether two signatures are the same up to whitespace.
fn same_signature(a: &str, b: &str) -> bool {
    normalize(a) == normalize(b)
}

fn compare(definition: &ImpactDefinition, signature: Option<String>, new_signature: &str) -> SignatureDefinition {
    let changed = signature
        .as_deref()
        .is_none_or(|old| !same_signature(old, new_signature));
    SignatureDefinition {
        path: definition.path.clone(),
        line: definition.line,
        kind: definition.kind.clone(),
        signature,
        changed,
    }
}

fn verdict(definitions: &[SignatureDefinition], sites: &Sites, trusted: bool) -> SignatureVerdict {
    let changed = definitions.iter().any(|d| d.changed);
    let unknown = definitions.iter().any(|d| d.signature.is_none());
    if changed && sites.proven_count() > 0 {
        SignatureVerdict::Breaking
    } else if !trusted || unknown || definitions.is_empty() || (changed && !sites.unverified.is_empty()) {
        SignatureVerdict::Unverified
    } else if changed {
        SignatureVerdict::NoCallers
    } else {
        SignatureVerdict::Unchanged
    }
}

impl Workspace {
    /// The indexed signature of the symbol `name` defined at `line` of `definition.path`.
    fn indexed_signature(&self, definition: &ImpactDefinition, name: &str) -> Option<String> {
        let store = self.store_read();
        let cache = self.cache.load_full();
        let (_, l1) = freshness::indexed_outline(&store, &cache, &definition.path)?;
        l1.symbols
            .iter()
            .find(|symbol| symbol.name == name && symbol.start_row + 1 == definition.line)
            .and_then(|symbol| symbol.signature.clone())
    }

    fn compare_definitions(
        &self,
        symbol: &str,
        new_signature: &str,
        response: &ImpactResponse,
    ) -> Vec<SignatureDefinition> {
        response
            .definitions
            .iter()
            .map(|definition| compare(definition, self.indexed_signature(definition, symbol), new_signature))
            .collect()
    }

    /// `basemind code signature-check`: the call sites a new signature of `symbol` would break.
    pub fn code_signature_check(&self, p: SignatureCheckParams) -> Result<SignatureCheckResponse, EngineError> {
        let started = std::time::Instant::now();
        if p.new_signature.trim().is_empty() {
            return Err(EngineError::invalid_argument(
                "`code signature-check`: the new signature is empty",
            ));
        }
        let response = self.direct_callers(&p.symbol)?;
        let definitions = self.compare_definitions(&p.symbol, &p.new_signature, &response);
        let sites = sort_sites(&response.callers, &PathRoles::from_scan(&self.config.scan));
        let verdict = verdict(&definitions, &sites, trustworthy(&response));
        Ok(SignatureCheckResponse {
            symbol: p.symbol,
            new_signature: p.new_signature,
            verdict,
            definitions,
            callers: sites.production,
            test_callers: sites.tests,
            other_root_callers: sites.other_roots,
            unverified: sites.unverified,
            truncated_reason: (cut_short(&response)).map(str::to_string),
            notes: response.notes,
            notice: response.notice,
            elapsed_us: elapsed_us(started),
        })
    }
}

#[cfg(test)]
#[path = "signature_check_tests.rs"]
mod tests;
