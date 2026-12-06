//! `basemind code context` (#681): the working set for a task in one call. A hybrid `code_search`
//! picks the seeds; the top seeds are expanded one hop over `code_refs` callers (graded by how the
//! call site resolved) and the definitions their bodies call; the result is packed under a token
//! budget with graded fidelity: the body for the top seeds, the declaration line for the next tier
//! and the callers, a pointer for the rest. It composes the other operations and keeps no index data
//! of its own.
//!
//! Truncation follows the `budgeted` / `truncated_reason` / `omitted` contract. The pack carries the
//! lifecycle `notice` while the index is not settled and then no `etag`, so an incomplete pack is
//! never reported unchanged.

#[cfg(not(feature = "code-search"))]
mod disabled {
    use crate::engine::error::EngineError;
    use crate::engine::types::task_context::{TaskContextParams, TaskContextResponse};
    use crate::engine::workspace::Workspace;

    impl Workspace {
        /// `basemind code context` in a build without the retrieval stack.
        pub fn task_context(&self, _p: TaskContextParams) -> Result<TaskContextResponse, EngineError> {
            Err(EngineError::feature_missing("code context", "code-search"))
        }
    }
}

#[cfg(feature = "code-search")]
mod enabled {
    use ahash::AHashSet;
    use serde_json::json;

    use crate::engine::budget::budget;
    use crate::engine::error::EngineError;
    use crate::engine::timing::elapsed_us;
    use crate::engine::types::LifecycleNotice;
    use crate::engine::types::code::{CodeReadParams, CodeReadResult, CodeSymbolsParams, SearchHitView};
    use crate::engine::types::search::{CodeSearchHit, CodeSearchParams};
    use crate::engine::types::task_context::{ContextItem, Fidelity, Role, TaskContextParams, TaskContextResponse};
    use crate::engine::workspace::Workspace;
    use crate::path::RelPath;

    use super::super::explain::{callees_of, callers_page, holding_callable};
    use super::super::task_context_pack::{BODY_LINES_MAX, Costs, assign, declaration, etag, grade, pointer_tokens};

    /// Seeds the search returns.
    const SEEDS_MAX: u32 = 10;
    /// Leading seeds expanded to callers and callees.
    const EXPAND_SEEDS: usize = 3;
    /// Leading seeds that rank for a body, and the seeds after them that rank for a declaration line.
    const BODY_SEEDS: usize = 3;
    const SIGNATURE_SEEDS: usize = 5;
    /// Call sites fetched per expanded seed, and the callers and callees kept of them.
    const CALLERS_FETCHED: usize = 20;
    const CALLERS_KEPT: usize = 5;
    const CALLEES_KEPT: usize = 5;
    /// Token budget handed to the search, which must not cut the seeds the pack ranks itself.
    const SEARCH_TOKENS: u32 = 50_000;
    /// Grade of a callee, between a bound caller and a name match: the resolution facts bind it.
    const CALLEE_GRADE: u8 = 2;
    const BUDGET_REASON: &str = "token_budget";
    /// The note of an `estimate`: finding callers and callees reads source, which an estimate never does.
    const ESTIMATE_UNEXPANDED: &str =
        "estimate: the callers and callees of the top seeds are not sized, because finding them reads source";

    /// A definition on its way into the pack, with what it needs to be read and ranked.
    struct Candidate {
        item: ContextItem,
        /// Last line of a seed's chunk, the span its body is read from.
        end_line: Option<u32>,
        /// What the item ranks for: the most fidelity the budget may give it.
        wanted: Fidelity,
    }

    /// The seeds of a pack, whichever way they were found.
    struct Seeded {
        seeds: Vec<Candidate>,
        notice: Option<LifecycleNotice>,
        /// What the seeds came from, for the coverage line.
        lanes: Vec<String>,
    }

    /// The texts read for a candidate.
    #[derive(Default)]
    struct Texts {
        signature: Option<String>,
        body: Option<String>,
    }

    impl Workspace {
        /// `basemind code context`: the working set for `p.task`, packed under `p.token_budget`.
        pub fn task_context(&self, p: TaskContextParams) -> Result<TaskContextResponse, EngineError> {
            let started = std::time::Instant::now();
            let task = p.task.trim().to_string();
            check(&task, &p)?;
            let token_budget = budget(p.token_budget).unwrap_or(u32::MAX);
            let mut notes = Vec::new();
            let Seeded {
                seeds,
                notice: search_notice,
                lanes,
            } = match p.symbol.as_deref() {
                Some(name) => self.symbol_seeds(name, p.path.as_deref())?,
                None => self.search_seeds(&task, p.path.as_deref(), &mut notes)?,
            };
            let seed_count = seeds.len();
            let related = if p.estimate {
                notes.push(ESTIMATE_UNEXPANDED.to_string());
                Vec::new()
            } else {
                self.expand(&seeds, &mut notes)
            };
            let candidates: Vec<Candidate> = seeds.into_iter().chain(related).collect();
            let texts: Vec<Texts> = candidates
                .iter()
                .map(|c| self.texts(c, p.estimate, &mut notes))
                .collect();
            let rows: Vec<(Fidelity, Costs)> = candidates
                .iter()
                .zip(&texts)
                .map(|(c, texts)| (c.wanted, costs(c, texts, p.estimate)))
                .collect();
            let fidelities = assign(&rows, u64::from(token_budget));
            let mut tokens = 0;
            let mut downgraded = false;
            let mut items = Vec::new();
            let packing = candidates.into_iter().zip(texts).zip(&rows).zip(fidelities);
            for (((candidate, texts), (_, spent)), fidelity) in packing {
                let Some(fidelity) = fidelity else { continue };
                downgraded |= fidelity < candidate.wanted;
                tokens += spent.at(fidelity).unwrap_or(spent.pointer);
                items.push(packed(candidate.item, fidelity, texts, p.estimate));
            }
            let omitted = rows.len() - items.len();
            let notice = self.lifecycle_notice().or(search_notice);
            let tag = (!p.estimate && notice.is_none()).then(|| etag(&items, token_budget));
            let unchanged = tag.is_some() && tag == p.if_none_match;
            let coverage = coverage(&items, seed_count, &lanes, omitted);
            Ok(TaskContextResponse {
                task,
                etag: tag,
                unchanged,
                estimate: p.estimate,
                coverage,
                tokens,
                token_budget,
                budgeted: omitted > 0 || downgraded,
                truncated: omitted > 0,
                truncated_reason: (omitted > 0).then_some(BUDGET_REASON.to_string()),
                omitted,
                items: if unchanged { Vec::new() } else { items },
                notes,
                notice,
                elapsed_us: elapsed_us(started),
            })
        }

        /// The seeds a hybrid search of `task` picks, best first.
        fn search_seeds(&self, task: &str, path: Option<&str>, notes: &mut Vec<String>) -> Result<Seeded, EngineError> {
            let page = self.code_search(search_params(task, path)?, &|| false)?;
            let ranking = page.ranking;
            notes.extend(
                ranking
                    .lanes_unavailable
                    .iter()
                    .map(|lane| format!("search lane `{}` did not run: {}", lane.lane, lane.reason)),
            );
            let seeds = ranking
                .hits
                .iter()
                .enumerate()
                .map(|(rank, hit)| seed(rank, hit))
                .collect();
            Ok(Seeded {
                seeds,
                notice: page.notice,
                lanes: ranking.lanes_ran,
            })
        }

        /// The definitions named exactly `name`, best first, as seeds: no search runs.
        fn symbol_seeds(&self, name: &str, path: Option<&str>) -> Result<Seeded, EngineError> {
            let found = self.code_symbols(CodeSymbolsParams {
                name: name.to_string(),
                kind: None,
                path: path.map(str::to_string),
                language: None,
                fuzzy: None,
                limit: Some(SEEDS_MAX),
                cursor: None,
                max_tokens: Some(SEARCH_TOKENS),
                changed: None,
            })?;
            let seeds = found
                .results
                .into_iter()
                .filter(|hit| hit.name == name)
                .enumerate()
                .map(|(rank, hit)| {
                    let end_line = self.definition_end(&hit);
                    symbol_seed(rank, hit, end_line)
                })
                .collect();
            Ok(Seeded {
                seeds,
                notice: found.notice,
                lanes: vec!["symbol".to_string()],
            })
        }

        /// The last line of the definition `hit` names, or its first line when that cannot be read.
        fn definition_end(&self, hit: &SearchHitView) -> u32 {
            let read = self.code_read(CodeReadParams {
                path: hit.path.clone(),
                symbol: Some(hit.name.clone()),
                kind: None,
                line: Some(hit.line),
                end_line: None,
            });
            match read {
                Ok(CodeReadResult::Symbol(symbol)) => symbol.end_line,
                _ => hit.line,
            }
        }

        /// The callers and callees of the leading expandable seeds, best graded first, without a
        /// definition the seeds already name.
        fn expand(&self, seeds: &[Candidate], notes: &mut Vec<String>) -> Vec<Candidate> {
            let mut seen = Seen::default();
            for seed in seeds {
                seen.admit(&seed.item);
            }
            let mut graded: Vec<(u8, Candidate)> = Vec::new();
            for seed in seeds.iter().filter(|seed| expandable(seed)).take(EXPAND_SEEDS) {
                let found = self.callers(seed, notes).into_iter().chain(self.callees(seed, notes));
                graded.extend(found.filter(|(_, c)| seen.admit(&c.item)));
            }
            graded.sort_by_key(|item| std::cmp::Reverse(item.0));
            graded.into_iter().map(|(_, candidate)| candidate).collect()
        }

        /// The definitions holding the best graded call sites of `seed`.
        fn callers(&self, seed: &Candidate, notes: &mut Vec<String>) -> Vec<(u8, Candidate)> {
            let item = &seed.item;
            let answer = match callers_page(self, &item.path, &item.symbol, item.line, CALLERS_FETCHED, None) {
                Ok(answer) => answer,
                Err(error) => {
                    notes.push(format!("callers of `{}`: {error}", item.symbol));
                    return Vec::new();
                }
            };
            let found: Vec<(u8, Candidate)> = answer
                .hits
                .iter()
                .filter(|hit| grade(hit.resolution) > 0)
                .filter_map(|hit| {
                    let (symbol, line) = holding_callable(self, &hit.path, hit.line)?;
                    let caller = ContextItem {
                        path: hit.path.clone(),
                        symbol,
                        line,
                        role: Role::Caller,
                        fidelity: Fidelity::Pointer,
                        resolution: Some(hit.resolution.as_str().to_string()),
                        text: None,
                    };
                    Some((grade(hit.resolution), related(caller, Fidelity::Signature)))
                })
                .collect();
            best_callers(found)
        }

        /// The definitions the body of `seed` calls that the resolution facts bind.
        fn callees(&self, seed: &Candidate, notes: &mut Vec<String>) -> Vec<(u8, Candidate)> {
            let item = &seed.item;
            match callees_of(self, &item.path, &item.symbol, item.line) {
                Ok(callees) => callees
                    .into_iter()
                    .filter_map(|callee| {
                        let callee_item = ContextItem {
                            path: callee.definition?,
                            symbol: callee.name,
                            line: 0,
                            role: Role::Callee,
                            fidelity: Fidelity::Pointer,
                            resolution: None,
                            text: None,
                        };
                        Some((CALLEE_GRADE, related(callee_item, Fidelity::Pointer)))
                    })
                    .take(CALLEES_KEPT)
                    .collect(),
                Err(reason) => {
                    notes.push(format!("callees of `{}`: {reason}", item.symbol));
                    Vec::new()
                }
            }
        }

        /// The signature and body of `candidate` as far as its fidelity ranking asks, read from the
        /// working tree; none in an `estimate`.
        fn texts(&self, candidate: &Candidate, estimate: bool, notes: &mut Vec<String>) -> Texts {
            let item = &candidate.item;
            if estimate || item.line == 0 || candidate.wanted == Fidelity::Pointer {
                return Texts::default();
            }
            let last = candidate
                .end_line
                .map_or(item.line, |end| end.min(item.line + BODY_LINES_MAX - 1));
            let mut span = |end: u32| {
                let read = self.code_read(CodeReadParams {
                    path: item.path.clone(),
                    symbol: None,
                    kind: None,
                    line: Some(item.line),
                    end_line: Some(end),
                });
                match read {
                    Ok(CodeReadResult::Span(span)) => Some(span.body),
                    Ok(CodeReadResult::Symbol(_)) => None,
                    Err(error) => {
                        notes.push(format!("{}:{}: {error}", item.path, item.line));
                        None
                    }
                }
            };
            if candidate.wanted == Fidelity::Body {
                let body = span(last);
                let signature = body.as_deref().and_then(declaration);
                return Texts { signature, body };
            }
            Texts {
                signature: span(item.line).as_deref().and_then(declaration),
                body: None,
            }
        }
    }

    /// The definitions already in the pack: by declaration line where one is known, and by name for a
    /// callee whose line is not.
    #[derive(Default)]
    struct Seen {
        located: AHashSet<(RelPath, String, u32)>,
        named: AHashSet<(RelPath, String)>,
    }

    impl Seen {
        /// Record `item`; false when the pack already holds that definition. Two definitions of one
        /// name in a file differ by line; a callee without a line matches any definition of its name.
        fn admit(&mut self, item: &ContextItem) -> bool {
            let name = (item.path.clone(), item.symbol.clone());
            if item.line == 0 {
                return self.named.insert(name);
            }
            let fresh = self.located.insert((name.0.clone(), name.1.clone(), item.line));
            self.named.insert(name);
            fresh
        }
    }

    /// The best graded caller definitions, each once: several call sites in one definition are one
    /// caller, so the cut keeps `CALLERS_KEPT` distinct ones.
    fn best_callers(mut found: Vec<(u8, Candidate)>) -> Vec<(u8, Candidate)> {
        found.sort_by_key(|item| std::cmp::Reverse(item.0));
        let mut seen = Seen::default();
        found.retain(|(_, candidate)| seen.admit(&candidate.item));
        found.truncate(CALLERS_KEPT);
        found
    }

    /// Refuse arguments the command cannot serve, naming the fix.
    fn check(task: &str, p: &TaskContextParams) -> Result<(), EngineError> {
        let refuse = |problem: &str| EngineError::invalid_argument(format!("`code context`: {problem}"));
        if task.is_empty() && p.symbol.is_none() {
            return Err(refuse(
                "`task` is empty; describe the work in plain words or name a `symbol` to seed from",
            ));
        }
        if p.symbol.as_deref().is_some_and(|name| name.trim().is_empty()) {
            return Err(refuse(
                "`symbol` is empty; pass the name of the definition to start from",
            ));
        }
        if p.token_budget == Some(0) {
            return Err(refuse("`token_budget` is 0; pass a positive number of tokens"));
        }
        if p.estimate && p.if_none_match.is_some() {
            return Err(refuse(
                "`estimate` reads nothing and has no `etag`; drop `if_none_match` or `estimate`",
            ));
        }
        Ok(())
    }

    fn search_params(task: &str, path: Option<&str>) -> Result<CodeSearchParams, EngineError> {
        serde_json::from_value(json!({
            "query": task,
            "path": path,
            "limit": SEEDS_MAX,
            "max_tokens": SEARCH_TOKENS,
        }))
        .map_err(|error| EngineError::internal(format!("`code context`: search arguments: {error}")))
    }

    /// What the seed at `rank` (0-based) ranks for.
    fn wanted_at(rank: usize) -> Fidelity {
        match rank {
            r if r < BODY_SEEDS => Fidelity::Body,
            r if r < BODY_SEEDS + SIGNATURE_SEEDS => Fidelity::Signature,
            _ => Fidelity::Pointer,
        }
    }

    fn seed_candidate(rank: usize, path: RelPath, symbol: String, line: u32, end_line: u32) -> Candidate {
        Candidate {
            item: ContextItem {
                path,
                symbol,
                line,
                role: Role::Seed,
                fidelity: Fidelity::Pointer,
                resolution: None,
                text: None,
            },
            end_line: Some(end_line),
            wanted: wanted_at(rank),
        }
    }

    /// The seed the search hit at `rank` (0-based) makes.
    fn seed(rank: usize, hit: &CodeSearchHit) -> Candidate {
        seed_candidate(
            rank,
            RelPath::from(hit.path.as_str()),
            hit.symbol.clone(),
            hit.line_start,
            hit.line_end,
        )
    }

    /// The seed the definition at `rank` (0-based) of a `symbol` seed makes.
    fn symbol_seed(rank: usize, hit: SearchHitView, end_line: u32) -> Candidate {
        seed_candidate(rank, hit.path, hit.name, hit.line, end_line)
    }

    fn related(item: ContextItem, wanted: Fidelity) -> Candidate {
        Candidate {
            item,
            end_line: None,
            wanted,
        }
    }

    /// A named seed in a tier that ranks for more than a pointer.
    fn expandable(seed: &Candidate) -> bool {
        !seed.item.symbol.is_empty() && seed.item.line > 0 && seed.wanted != Fidelity::Pointer
    }

    fn costs(candidate: &Candidate, texts: &Texts, estimate: bool) -> Costs {
        let pointer = pointer_tokens(&candidate.item);
        if !estimate {
            return Costs::measured(pointer, texts.signature.as_deref(), texts.body.as_deref());
        }
        let line = candidate.item.line;
        let body_lines = (candidate.wanted == Fidelity::Body)
            .then(|| candidate.end_line.map_or(1, |end| end.saturating_sub(line) + 1));
        Costs::estimated(pointer, body_lines, candidate.wanted >= Fidelity::Signature && line > 0)
    }

    /// `item` at `fidelity`, with the text it carries.
    fn packed(mut item: ContextItem, fidelity: Fidelity, texts: Texts, estimate: bool) -> ContextItem {
        item.fidelity = fidelity;
        item.text = match fidelity {
            _ if estimate => None,
            Fidelity::Body => texts.body,
            Fidelity::Signature => texts.signature,
            Fidelity::Pointer => None,
        };
        item
    }

    fn coverage(items: &[ContextItem], seeds: usize, lanes: &[String], omitted: usize) -> String {
        let role = |role: Role| items.iter().filter(|item| item.role == role).count();
        let fidelity = |fidelity: Fidelity| items.iter().filter(|item| item.fidelity == fidelity).count();
        format!(
            "{seeds} seeds from the {} search, {} of them kept, with {} callers and {} callees of the top {EXPAND_SEEDS} \
             seeds; {} bodies, {} signatures, {} pointers, {omitted} left out",
            lanes.join("+"),
            role(Role::Seed),
            role(Role::Caller),
            role(Role::Callee),
            fidelity(Fidelity::Body),
            fidelity(Fidelity::Signature),
            fidelity(Fidelity::Pointer),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn params(task: &str) -> TaskContextParams {
            TaskContextParams {
                task: task.to_string(),
                ..TaskContextParams::default()
            }
        }

        #[test]
        fn an_empty_task_a_zero_budget_and_an_estimate_with_an_etag_are_refused() {
            assert!(
                check("", &params(""))
                    .unwrap_err()
                    .to_string()
                    .contains("`task` is empty")
            );
            let zero = TaskContextParams {
                token_budget: Some(0),
                ..params("a")
            };
            assert!(
                check("a", &zero)
                    .unwrap_err()
                    .to_string()
                    .contains("`token_budget` is 0")
            );
            let both = TaskContextParams {
                estimate: true,
                if_none_match: Some("x".into()),
                ..params("a")
            };
            assert!(check("a", &both).unwrap_err().to_string().contains("`estimate`"));
            assert!(check("a", &params("a")).is_ok());
        }

        #[test]
        fn a_symbol_stands_in_for_the_task_and_an_empty_symbol_is_refused() {
            let symbol = |name: &str| TaskContextParams {
                symbol: Some(name.to_string()),
                ..params("")
            };
            assert!(check("", &symbol("open")).is_ok());
            assert!(
                check("", &symbol("  "))
                    .unwrap_err()
                    .to_string()
                    .contains("`symbol` is empty")
            );
        }

        #[test]
        fn a_symbol_seed_ranks_by_position_and_reads_to_the_definitions_end() {
            let view = |name: &str, line: u32| SearchHitView {
                path: RelPath::from("src/a.rs"),
                line,
                kind: "function".to_string(),
                name: name.to_string(),
                signature: None,
                stale: false,
            };
            let first = symbol_seed(0, view("open", 12), 40);
            assert_eq!(
                (
                    first.item.symbol.as_str(),
                    first.item.line,
                    first.end_line,
                    first.wanted
                ),
                ("open", 12, Some(40), Fidelity::Body)
            );
            assert_eq!(first.item.role, Role::Seed);
            assert_eq!(symbol_seed(9, view("open", 12), 40).wanted, Fidelity::Pointer);
        }

        #[test]
        fn the_search_arguments_parse_with_and_without_a_path() {
            assert!(search_params("a task", None).is_ok());
            assert!(search_params("a task", Some("src/")).is_ok());
        }

        fn hit(symbol: &str, line: u32, end: u32) -> CodeSearchHit {
            serde_json::from_value(json!({
                "path": "src/a.rs", "chunk_id": "c", "symbol": symbol, "kind": "function", "lang": "rust",
                "line": line, "end_line": end, "byte_start": 0, "byte_end": 1,
            }))
            .expect("a hit")
        }

        #[test]
        fn seeds_rank_for_a_body_then_a_signature_then_a_pointer() {
            let wanted: Vec<Fidelity> = (0..10).map(|rank| seed(rank, &hit("f", 1, 9)).wanted).collect();
            assert_eq!(wanted[..3], [Fidelity::Body; 3]);
            assert_eq!(wanted[3..8], [Fidelity::Signature; 5]);
            assert_eq!(wanted[8..], [Fidelity::Pointer; 2]);
        }

        fn caller(symbol: &str, line: u32) -> (u8, Candidate) {
            let mut item = seed(0, &hit(symbol, line, line)).item;
            item.role = Role::Caller;
            (3, related(item, Fidelity::Signature))
        }

        #[test]
        fn several_call_sites_in_one_definition_do_not_crowd_out_other_callers() {
            let mut found: Vec<_> = (0..CALLERS_KEPT).map(|_| caller("a", 1)).collect();
            found.push(caller("b", 9));
            let kept: Vec<_> = best_callers(found).into_iter().map(|(_, c)| c.item.symbol).collect();
            assert_eq!(kept, ["a", "b"]);
        }

        #[test]
        fn two_methods_of_one_name_in_a_file_are_two_definitions() {
            let mut seen = Seen::default();
            assert!(seen.admit(&caller("run", 10).1.item));
            assert!(seen.admit(&caller("run", 40).1.item));
            assert!(!seen.admit(&caller("run", 40).1.item));
            let mut callee = caller("run", 0).1.item;
            assert!(!seen.admit(&callee));
            callee.symbol = "other".into();
            assert!(seen.admit(&callee));
            assert!(!seen.admit(&callee));
        }

        #[test]
        fn an_estimate_charges_the_lines_of_a_body_and_reads_nothing() {
            let candidate = seed(0, &hit("f", 10, 29));
            let got = costs(&candidate, &Texts::default(), true);
            assert_eq!(got.body, Some(got.pointer + 20 * 12));
            assert!(got.signature.is_some());
        }

        #[test]
        fn a_seed_without_a_symbol_is_not_expanded() {
            assert!(expandable(&seed(0, &hit("f", 1, 9))));
            assert!(!expandable(&seed(0, &hit("", 1, 9))));
            assert!(!expandable(&seed(9, &hit("f", 1, 9))));
        }

        #[test]
        fn a_packed_item_carries_the_text_of_its_fidelity_and_none_in_an_estimate() {
            let texts = || Texts {
                signature: Some("fn f()".into()),
                body: Some("fn f() {}".into()),
            };
            let item = || seed(0, &hit("f", 1, 1)).item;
            assert_eq!(
                packed(item(), Fidelity::Body, texts(), false).text.as_deref(),
                Some("fn f() {}")
            );
            assert_eq!(
                packed(item(), Fidelity::Signature, texts(), false).text.as_deref(),
                Some("fn f()")
            );
            assert_eq!(packed(item(), Fidelity::Pointer, texts(), false).text, None);
            assert_eq!(packed(item(), Fidelity::Body, texts(), true).text, None);
        }
    }
}
