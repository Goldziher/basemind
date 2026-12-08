//! Body of `code_refs` relation `implementations`.
//!
//! Mirrors the structure of `calls.rs`: a full-partition scan over
//! `implementations_by_trait` with a `memmem` case-sensitive substring filter,
//! bounded by `scan_cap = limit * 8`, with optional language and language-family filtering, over
//! the session's index.

use std::ops::Bound;

use super::callers_page::language_family;
use super::calls_scan::SCAN_KEYS_EXAMINED_MAX;
use super::matching::Matching;
use crate::engine::MapCache;
use crate::engine::cursor::Cursor;
use crate::engine::error::EngineError;
use crate::engine::ops::{SEARCH_LIMIT_DEFAULT, search_limit};
use crate::engine::types::LifecycleNotice;
use crate::engine::types::refs::{FindImplementationsParams, FindImplementationsResponse, ImplementationHit};
use crate::path::RelPath;

/// The language filters of an implementation scan: an exact language (the engine parameter keeps
/// the axis the index filter already had; `code_refs` itself passes none) and the family the pinned
/// or uniquely defined base belongs to.
#[derive(Clone, Copy, Default)]
pub(crate) struct ImplLanguage<'a> {
    pub language: Option<&'a str>,
    pub family: Option<&'a str>,
}

/// One page of the implementation scan, before the token budget is applied.
pub struct ImplScanPage {
    pub total: usize,
    pub total_is_partial: bool,
    pub hits: Vec<ImplementationHit>,
    /// Parallel to `hits`: each hit's index key, so a token budget can re-anchor the cursor.
    pub hit_keys: Vec<Vec<u8>>,
    /// Whether matches remain past this page; the cursor is the last hit's key.
    pub has_more: bool,
    /// The last key examined, when the scan stopped at
    /// `SCAN_KEYS_EXAMINED_MAX` with room left
    /// on the page; the cursor is then this key. Never set together with `has_more`.
    pub stopped_after: Option<Vec<u8>>,
}

/// Body of `code_refs` relation `implementations`. Scans `implementations_by_trait` with a
/// case-sensitive substring filter on `trait_name`, returning up to `limit` hits with optional
/// language filtering, then applies the token budget.
pub(crate) fn run_find_implementations(
    idx: &dyn crate::index::view::IndexView,
    params: FindImplementationsParams,
    pinned_family: Option<&str>,
    cache: &MapCache,
    estimate: &dyn crate::engine::tokens::TokenEstimate,
    notice: impl FnOnce() -> Option<LifecycleNotice>,
) -> Result<FindImplementationsResponse, EngineError> {
    let (limit, limit_clamped) = search_limit(params.limit, SEARCH_LIMIT_DEFAULT);
    let cursor_bytes = params.cursor.as_ref().map(|c| c.decode_fjall()).transpose()?;
    let matching = Matching::from_substring(params.substring);
    // A base pinned to a definition has one language family; an unpinned name has one only when
    // every definition of it falls in the same family, and a name defined in several families is
    // answered across them with a note.
    let (family, family_note) = match pinned_family {
        Some(family) => (Some(family.to_string()), None),
        None => definition_family(idx, cache, &params.trait_name, matching),
    };
    let page = scan_impls_session(
        idx,
        cache,
        &params.trait_name,
        matching,
        ImplLanguage {
            language: params.language.as_deref(),
            family: family.as_deref(),
        },
        limit,
        cursor_bytes.as_deref(),
    )?;
    let ImplScanPage {
        total,
        total_is_partial,
        hits,
        hit_keys,
        has_more,
        stopped_after,
    } = page;
    let next_cursor = if has_more {
        hit_keys.last().map(|k| Cursor::encode_fjall(k))
    } else {
        stopped_after.as_deref().map(Cursor::encode_fjall)
    };
    let hits: Vec<_> = hits.into_iter().map(|hit| hit.named(&params.trait_name)).collect();
    let budget = crate::engine::budget::apply_budget_by_path(hits, params.max_tokens, estimate);
    let (hits, budgeted, next_cursor) = if budget.budgeted {
        let kept = budget.items.len();
        let cursor = hit_keys.get(kept - 1).map(|k| Cursor::encode_fjall(k));
        (budget.items, true, cursor)
    } else {
        (budget.items, false, next_cursor)
    };

    let mut notes = external_base_note(idx, &params.trait_name, total, matching);
    notes.extend(family_note);
    Ok(FindImplementationsResponse {
        total,
        truncated: total_is_partial,
        truncated_reason: total_is_partial.then_some((crate::engine::types::SCAN_CAP).to_string()),
        budgeted,
        limit_clamped,
        hits,
        resolution_note: None,
        next_cursor,
        notes,
        notice: notice(),
    })
}

/// The note an empty answer carries when the base is defined nowhere in the index: implementations
/// are matched on the base's name as written, so a base from outside the repository (a library
/// class) lists the subtypes whose declaration spells that name, and none when no one does.
fn external_base_note(
    idx: &dyn crate::index::view::IndexView,
    trait_name: &str,
    total: usize,
    matching: Matching,
) -> Vec<String> {
    let external = total == 0 && matching == Matching::Exact && idx.symbols_by_name_lookup(trait_name, 1).is_empty();
    if !external {
        return Vec::new();
    }
    vec![format!(
        "`{trait_name}` is defined nowhere in the index, so implementations are matched by its textual name \
         only: a subtype of a base from outside the repository is found when its declaration spells that name"
    )]
}

/// How many definitions of one name are sampled to decide a family. A name with more is answered
/// unscoped: narrowing on a sample could drop another family's rows with nothing to show for it.
const DEFINITIONS_SAMPLE_MAX: usize = 32;

/// The language family a unique exact definition of `name` belongs to, and the note an unpinned name
/// with definitions in several families carries. `None` for the family when the name has no
/// definition (an external base), is defined more than once, its definitions span one family
/// without naming which, or under a substring match, where the matched names are not one
/// definition. Only a unique definition is inferred from, so a caller who did not pin the base is
/// never narrowed to a subset the answer does not name.
fn definition_family(
    idx: &dyn crate::index::view::IndexView,
    cache: &MapCache,
    name: &str,
    matching: Matching,
) -> (Option<String>, Option<String>) {
    if matching != Matching::Exact {
        return (None, None);
    }
    let definitions = idx.symbols_by_name_lookup(name, DEFINITIONS_SAMPLE_MAX + 1);
    let mut families: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for (_, _, path, _) in &definitions {
        if let Some(language) = cache.language_of(path) {
            families.insert(language_family(language));
        }
    }
    if families.len() > 1 {
        return (
            None,
            Some(format!(
                "`{name}` is defined in more than one language family ({}), so implementations from every \
                 family are listed; pass `path` to scope them to one definition",
                families.into_iter().collect::<Vec<_>>().join(", ")
            )),
        );
    }
    if definitions.len() == 1 {
        return (families.into_iter().next().map(str::to_string), None);
    }
    (None, None)
}

/// The Fjall `implementations_by_trait` scan. The three environment lookups it needs — whether a
/// file is of the requested language, whether it is in the requested family, and a hit's
/// `(row, col)` — are injected, because the session answers them from its in-RAM map while the
/// daemon answers them from its store, and both must run this exact loop.
#[allow(
    clippy::too_many_arguments,
    reason = "one scan loop shared by the session and the daemon, which differ in the two injected lookups"
)]
pub(crate) fn scan_impls_fjall(
    idx: &dyn crate::index::view::IndexView,
    trait_name: &str,
    matching: Matching,
    languages: ImplLanguage<'_>,
    limit: usize,
    cursor_after: Option<&[u8]>,
    language_matches: impl Fn(&RelPath, &str) -> bool,
    family_matches: impl Fn(&RelPath, &str) -> bool,
    row_col: impl Fn(&RelPath, u32) -> (u32, u32),
) -> Result<ImplScanPage, EngineError> {
    scan_impls_examining(
        idx,
        trait_name,
        matching,
        languages,
        limit,
        cursor_after,
        language_matches,
        family_matches,
        row_col,
        SCAN_KEYS_EXAMINED_MAX,
    )
}

/// [`scan_impls_fjall`] with the examined-keys cap as an argument, so a test can reach it.
#[allow(clippy::too_many_arguments, reason = "scan_impls_fjall plus the cap it fixes")]
pub(crate) fn scan_impls_examining(
    idx: &dyn crate::index::view::IndexView,
    trait_name: &str,
    matching: Matching,
    languages: ImplLanguage<'_>,
    limit: usize,
    cursor_after: Option<&[u8]>,
    language_matches: impl Fn(&RelPath, &str) -> bool,
    family_matches: impl Fn(&RelPath, &str) -> bool,
    row_col: impl Fn(&RelPath, u32) -> (u32, u32),
    examine_cap: usize,
) -> Result<ImplScanPage, EngineError> {
    let examine_cap = examine_cap.max(1);
    let finder = memchr::memmem::Finder::new(trait_name.as_bytes());
    let lower: Bound<Vec<u8>> = match cursor_after {
        Some(k) => Bound::Excluded(k.to_vec()),
        None => Bound::Unbounded,
    };
    let scan_cap = limit.saturating_mul(8).max(2_000);
    let mut hits: Vec<ImplementationHit> = Vec::with_capacity(limit.min(64));
    let mut hit_keys: Vec<Vec<u8>> = Vec::with_capacity(limit.min(64));
    let mut total: usize = 0;
    let mut total_is_partial = false;
    let mut has_more = false;
    let mut matched: usize = 0;

    let wanted = trait_name;
    let mut last_examined: Option<crate::index::view::IndexBytes> = None;
    let mut stopped_after: Option<Vec<u8>> = None;
    for (examined, guard) in idx.trait_keys_matching(trait_name, cursor_after, lower).enumerate() {
        let (k, _) = guard.map_err(|e| EngineError::internal(format!("impl index iter: {e}")))?;
        // Checked on the key that follows the cap, so a scan that ends exactly there is complete.
        if examined >= examine_cap {
            total_is_partial = true;
            stopped_after = last_examined.take().map(|key| key.to_vec());
            break;
        }

        let accepted = crate::index::keys::parse_impl_by_trait(&k).filter(|(trait_name, _, rel, _)| {
            finder.find(trait_name.as_bytes()).is_some()
                && matching.accepts_trait(trait_name, wanted)
                && languages
                    .language
                    .is_none_or(|lang_filter| language_matches(rel, lang_filter))
                && languages.family.is_none_or(|family| family_matches(rel, family))
        });
        let Some((trait_name, impl_type, rel, start_byte)) = accepted else {
            last_examined = Some(k);
            continue;
        };

        total += 1;
        matched += 1;

        if hits.len() < limit {
            let (start_row, start_col) = row_col(&rel, start_byte);
            hits.push(ImplementationHit {
                path: rel,
                trait_name,
                impl_type,
                start_row,
                start_col,
                symbol_id: None,
                qualified_name: None,
                span: None,
                stale: false,
            });
            hit_keys.push(k.to_vec());
        } else {
            has_more = true;
        }

        if matched >= scan_cap {
            total_is_partial = true;
            break;
        }
        last_examined = Some(k);
    }
    Ok(ImplScanPage {
        total,
        total_is_partial,
        hits,
        hit_keys,
        has_more,
        stopped_after: if has_more { None } else { stopped_after },
    })
}

/// [`scan_impls_fjall`] with the session's environment: language from the in-RAM file view and
/// `(row, col)` from the cached L1 outline.
pub(crate) fn scan_impls_session(
    idx: &dyn crate::index::view::IndexView,
    cache: &MapCache,
    trait_name: &str,
    matching: Matching,
    languages: ImplLanguage<'_>,
    limit: usize,
    cursor_after: Option<&[u8]>,
) -> Result<ImplScanPage, EngineError> {
    scan_impls_fjall(
        idx,
        trait_name,
        matching,
        languages,
        limit,
        cursor_after,
        |rel, lang| cache.language_of(rel) == Some(lang),
        |rel, family| {
            cache
                .language_of(rel)
                .is_none_or(|lang| language_family(lang) == family)
        },
        |rel, start_byte| resolve_impl_row_col(cache, rel, start_byte),
    )
}

/// Look up `(start_row, start_col)` for an `Implementation` record from the in-RAM L1
/// cache. Falls back to `(0, 0)` when the cache entry is absent or the matching
/// `Implementation` record isn't found (e.g. an older blob predating the field).
///
/// `start_byte` is the sole discriminant: an impl/class block has a unique byte offset
/// within a file, so no additional fields are needed.
fn resolve_impl_row_col(cache: &MapCache, rel: &RelPath, start_byte: u32) -> (u32, u32) {
    cache.get(rel).map_or((0, 0), |l1| impl_row_col(&l1, start_byte))
}

/// `(start_row, start_col)` of the implementation at `start_byte` in an already-decoded outline,
/// or `(0, 0)` when it has no such record. Shared by the session (cached L1) and the daemon
/// (blob read) so the two report identical positions.
pub(crate) fn impl_row_col(l1: &crate::extract::FileMapL1, start_byte: u32) -> (u32, u32) {
    l1.implementations
        .iter()
        .find(|i| i.start_byte == start_byte)
        .map_or((0, 0), |imp| (imp.start_row + 1, imp.start_col))
}

#[cfg(test)]
#[path = "impls_tests.rs"]
mod tests;
