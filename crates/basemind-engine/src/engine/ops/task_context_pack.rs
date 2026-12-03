//! The packing half of `basemind code context` (#681): what each item of a working set costs at each
//! fidelity, and which fidelity each gets under the token budget. No index access, so the budget
//! rules are tested on their own.

use crate::engine::tokens::bytes_to_tokens;
use crate::engine::types::refs::Resolution;
use crate::engine::types::task_context::{ContextItem, Fidelity};

/// Lines of a definition a body carries at most.
pub(super) const BODY_LINES_MAX: u32 = 200;
/// Tokens an `estimate` charges per body line.
const BODY_TOKENS_PER_LINE: u64 = 12;
/// Tokens an `estimate` charges for a declaration line.
const SIGNATURE_TOKENS: u64 = 20;
/// A body is carried only when it costs at most this fraction (1 / `BODY_SHARE`) of what is left, so
/// one long definition cannot take the whole budget from the items ranked after it.
const BODY_SHARE: u64 = 2;

/// What an item costs at each fidelity; `None` where the item has no such form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Costs {
    pub(super) pointer: u64,
    pub(super) signature: Option<u64>,
    pub(super) body: Option<u64>,
}

impl Costs {
    /// The cost at `fidelity`.
    pub(super) fn at(self, fidelity: Fidelity) -> Option<u64> {
        match fidelity {
            Fidelity::Pointer => Some(self.pointer),
            Fidelity::Signature => self.signature,
            Fidelity::Body => self.body,
        }
    }

    /// Costs of an item whose texts are in hand.
    pub(super) fn measured(pointer: u64, signature: Option<&str>, body: Option<&str>) -> Self {
        let with = |text: &str| pointer + text_tokens(text);
        Self {
            pointer,
            signature: signature.map(with),
            body: body.map(with),
        }
    }

    /// Costs of an item whose texts are not read: a body of `body_lines` lines, a declaration line.
    pub(super) fn estimated(pointer: u64, body_lines: Option<u32>, signature: bool) -> Self {
        Self {
            pointer,
            signature: signature.then_some(pointer + SIGNATURE_TOKENS),
            body: body_lines.map(|lines| pointer + u64::from(lines.min(BODY_LINES_MAX)) * BODY_TOKENS_PER_LINE),
        }
    }
}

/// Bytes of the `"text":` key a serialized item carries around its text.
const TEXT_KEY_BYTES: u64 = 7;

/// Tokens of `text` as the response carries it: a JSON string, with its quotes and escapes, under
/// its key.
fn text_tokens(text: &str) -> u64 {
    let serialized = serde_json::to_string(text).map_or(text.len() as u64 + 2, |json| json.len() as u64);
    bytes_to_tokens(serialized + TEXT_KEY_BYTES)
}

/// Estimated tokens of an item written as a pointer.
pub(super) fn pointer_tokens(item: &ContextItem) -> u64 {
    serde_json::to_vec(item).map_or(1, |bytes| bytes_to_tokens(bytes.len() as u64).max(1))
}

/// The fidelity each item gets, in rank order. An item gets the most it ranked for (`wanted`) that
/// it has a form for and that fits what is left of `budget`, and one that fits at no fidelity gets
/// `None`, as does every item after it: the pack is a prefix of the ranking.
pub(super) fn assign(rows: &[(Fidelity, Costs)], budget: u64) -> Vec<Option<Fidelity>> {
    let mut remaining = budget;
    let mut full = false;
    rows.iter()
        .map(|(wanted, costs)| {
            if full {
                return None;
            }
            let chosen = [Fidelity::Body, Fidelity::Signature, Fidelity::Pointer]
                .into_iter()
                .filter(|fidelity| fidelity <= wanted)
                .find_map(|fidelity| {
                    let cost = costs.at(fidelity)?;
                    let share = fidelity != Fidelity::Body || cost <= remaining / BODY_SHARE;
                    (cost <= remaining && share).then_some((fidelity, cost))
                });
            match chosen {
                Some((fidelity, cost)) => {
                    remaining -= cost;
                    Some(fidelity)
                }
                None => {
                    full = true;
                    None
                }
            }
        })
        .collect()
}

/// How far a call site's resolution grade backs the caller or callee it brought in: 3 for a site
/// bound to the definition, 2 for a local or route binding, 1 for a name match, unique or not, 0 for a site that
/// binds elsewhere or to nothing indexed, which the pack leaves out.
pub(super) fn grade(resolution: Resolution) -> u8 {
    match resolution {
        Resolution::SameFile | Resolution::Imported => 3,
        Resolution::ScopeResolved | Resolution::PathMatch => 2,
        Resolution::NameOnly | Resolution::NameUnique => 1,
        Resolution::Elsewhere | Resolution::External => 0,
    }
}

/// The first non-blank line of `text`, as the declaration line.
pub(super) fn declaration(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim_end)
        .find(|line| !line.trim().is_empty())
        .map(str::to_string)
}

/// Hash of a pack's items and budget, 16 hex digits.
pub(super) fn etag(items: &[ContextItem], token_budget: u32) -> String {
    let bytes = serde_json::to_vec(&(token_budget, items)).unwrap_or_default();
    blake3::hash(&bytes).to_hex().as_str()[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::task_context::Role;

    const ALL: Costs = Costs {
        pointer: 5,
        signature: Some(10),
        body: Some(100),
    };

    fn item(symbol: &str) -> ContextItem {
        ContextItem {
            path: "src/a.rs".into(),
            symbol: symbol.to_string(),
            line: 3,
            role: Role::Seed,
            fidelity: Fidelity::Pointer,
            resolution: None,
            text: None,
        }
    }

    #[test]
    fn an_item_gets_the_fidelity_it_ranked_for_when_the_budget_allows() {
        let got = assign(
            &[
                (Fidelity::Body, ALL),
                (Fidelity::Signature, ALL),
                (Fidelity::Pointer, ALL),
            ],
            1000,
        );
        assert_eq!(
            got,
            [Some(Fidelity::Body), Some(Fidelity::Signature), Some(Fidelity::Pointer)]
        );
    }

    #[test]
    fn a_body_over_its_share_of_what_is_left_drops_to_a_signature() {
        let got = assign(&[(Fidelity::Body, ALL), (Fidelity::Pointer, ALL)], 150);
        assert_eq!(got, [Some(Fidelity::Signature), Some(Fidelity::Pointer)]);
    }

    #[test]
    fn a_body_within_half_of_the_budget_is_kept() {
        assert_eq!(assign(&[(Fidelity::Body, ALL)], 200), [Some(Fidelity::Body)]);
        assert_eq!(assign(&[(Fidelity::Body, ALL)], 199), [Some(Fidelity::Signature)]);
    }

    #[test]
    fn an_item_without_a_form_takes_the_next_lower_one() {
        let pointer_only = Costs {
            pointer: 5,
            signature: None,
            body: None,
        };
        assert_eq!(
            assign(&[(Fidelity::Body, pointer_only)], 100),
            [Some(Fidelity::Pointer)]
        );
    }

    #[test]
    fn the_pack_is_a_prefix_of_the_ranking_once_one_item_does_not_fit() {
        let got = assign(
            &[
                (Fidelity::Pointer, ALL),
                (Fidelity::Pointer, ALL),
                (Fidelity::Pointer, ALL),
            ],
            9,
        );
        assert_eq!(got, [Some(Fidelity::Pointer), None, None]);
    }

    #[test]
    fn the_spent_costs_never_pass_the_budget() {
        let rows = [
            (Fidelity::Body, ALL),
            (Fidelity::Signature, ALL),
            (Fidelity::Pointer, ALL),
        ];
        for budget in 0..400 {
            let spent: u64 = assign(&rows, budget)
                .iter()
                .zip(&rows)
                .filter_map(|(fidelity, (_, costs))| costs.at((*fidelity)?))
                .sum();
            assert!(spent <= budget, "{spent} > {budget}");
        }
    }

    #[test]
    fn measured_costs_count_the_text_and_estimated_costs_the_lines() {
        let measured = Costs::measured(4, Some("fn a()"), Some(&"x".repeat(40)));
        assert_eq!(
            (measured.signature, measured.body),
            (
                Some(4 + bytes_to_tokens(6 + 2 + TEXT_KEY_BYTES)),
                Some(4 + bytes_to_tokens(40 + 2 + TEXT_KEY_BYTES))
            )
        );
        let estimated = Costs::estimated(4, Some(1000), true);
        assert_eq!(estimated.body, Some(4 + 200 * 12));
        assert_eq!(estimated.signature, Some(24));
        assert_eq!(Costs::estimated(4, None, false).signature, None);
    }

    #[test]
    fn escaped_text_costs_what_its_serialized_form_does() {
        let plain = Costs::measured(0, Some(&"a".repeat(400)), None).signature;
        let escaped = Costs::measured(0, Some(&"\\".repeat(400)), None).signature;
        assert_eq!(escaped, Some(bytes_to_tokens(800 + 2 + TEXT_KEY_BYTES)));
        assert!(escaped > plain);
    }

    #[test]
    fn a_resolution_grade_orders_bound_sites_over_name_matches_and_drops_foreign_ones() {
        assert!(grade(Resolution::Imported) > grade(Resolution::ScopeResolved));
        assert!(grade(Resolution::ScopeResolved) > grade(Resolution::NameOnly));
        assert_eq!(grade(Resolution::Elsewhere), 0);
        assert_eq!(grade(Resolution::External), 0);
    }

    #[test]
    fn a_declaration_is_the_first_non_blank_line() {
        assert_eq!(declaration("\n  \nfn a() {  \n  1\n}").as_deref(), Some("fn a() {"));
        assert_eq!(declaration("  \n"), None);
    }

    #[test]
    fn the_etag_follows_the_items_and_the_budget() {
        let a = etag(&[item("a")], 6000);
        assert_eq!(a.len(), 16);
        assert_eq!(a, etag(&[item("a")], 6000));
        assert_ne!(a, etag(&[item("b")], 6000));
        assert_ne!(a, etag(&[item("a")], 3000));
    }
}
