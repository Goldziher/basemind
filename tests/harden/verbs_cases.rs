//! The golden queries of the verb pass, one table for every tool. Paths and symbol names are fixed;
//! every expected line is read from the file on disk when the table is built, so a case panics with
//! the file and needle when the code it names is gone.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};

use super::{
    Case, Expect, Judgement, RESOLUTIONS, file_paths, grep_hits, line_of, number, ref_rows, source_lines, symbol_rows,
    under,
};

const OPS: &str = "crates/basemind-engine/src/engine/ops/";
const FIND: &str = "crates/basemind-engine/src/engine/ops/find_files.rs";
const READ: &str = "crates/basemind-engine/src/engine/ops/code_read.rs";
const SYMS: &str = "crates/basemind-engine/src/engine/ops/code_symbols.rs";

fn judge(check: impl Fn(&Value) -> Judgement + 'static) -> Expect {
    Expect::Judge(Box::new(check))
}

fn set(items: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    items.into_iter().collect()
}

fn at(path: &str, line: u32) -> String {
    format!("{path}:{line}")
}

/// `code_symbols` rows as `path:line`, and a miss for each row whose text lacks `needle`.
fn symbol_places(body: &Value, needle: &str, judgement: &mut Judgement) -> BTreeSet<String> {
    let rows = symbol_rows(body);
    for (path, line, text) in &rows {
        if !text.contains(needle) {
            judgement.spurious(format!("{path}:{line} does not name `{needle}`: {text}"));
        }
    }
    rows.into_iter().map(|(path, line, _)| at(&path, line)).collect()
}

/// The call sites of a `code_refs` answer, each graded: every class is one `resolution.<class>` fact,
/// and a class the tool does not document is a miss.
fn grade_refs(body: &Value, only_in: Option<&str>) -> (Judgement, BTreeSet<String>) {
    let mut judgement = Judgement::default();
    let mut places = BTreeSet::new();
    for (path, line, resolution) in ref_rows(body) {
        if !RESOLUTIONS.contains(&resolution.as_str()) {
            judgement.miss(format!("unknown resolution `{resolution}` at {path}:{line}"));
        }
        if only_in.is_some_and(|file| file != path) {
            judgement.spurious(format!(
                "call site outside {}: {path}:{line}",
                only_in.unwrap_or_default()
            ));
        }
        let key = format!("resolution.{resolution}");
        let count = judgement.facts.get(&key).copied().unwrap_or(0);
        judgement.fact(key, count + 1);
        places.insert(at(&path, u32::try_from(line).unwrap_or(0)));
    }
    (judgement, places)
}

fn outline_case(root: &Path) -> Case {
    let lines = source_lines(root, READ);
    let expected: Vec<(&'static str, u32)> = ["read_span", "read_lines", "cap_body", "run_expand"]
        .into_iter()
        .map(|name| (name, line_of(root, READ, &format!("fn {name}("))))
        .collect();
    Case::new(
        "code_outline:ranges",
        "code_outline",
        json!({ "path": READ }),
        judge(move |body| {
            let mut judgement = Judgement::default();
            let symbols = body
                .get("symbols")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for (name, line) in &expected {
                let found = symbols
                    .iter()
                    .find(|symbol| symbol.get("name").and_then(Value::as_str) == Some(*name));
                let Some(symbol) = found else {
                    judgement.miss(format!("no symbol `{name}`"));
                    continue;
                };
                let start = symbol.get("line").and_then(number).unwrap_or(0);
                let end = symbol.get("end_line").and_then(number).unwrap_or(0);
                let closing = lines.get((end as usize).wrapping_sub(1)).map(|text| text.trim_end());
                if start != u64::from(*line) {
                    judgement.miss(format!("`{name}` starts at {start}, expected {line}"));
                } else if end <= start || closing != Some("}") {
                    judgement.miss(format!(
                        "`{name}` ends at {end}: {closing:?}, expected its closing brace"
                    ));
                } else {
                    judgement.hit();
                }
            }
            judgement
        }),
    )
}

fn read_symbol_case(root: &Path) -> Case {
    let lines = source_lines(root, READ);
    let start = line_of(root, READ, "fn cap_body(");
    let end = lines
        .iter()
        .enumerate()
        .skip(start as usize)
        .find(|(_, text)| text.trim_end() == "}")
        .map(|(at, _)| at as u32 + 1)
        .expect("cap_body has a closing brace");
    let expected = lines[start as usize - 1..end as usize].join("\n");
    Case::new(
        "code_read:symbol",
        "code_read",
        json!({ "path": READ, "symbol": "cap_body" }),
        judge(move |body| {
            let mut judgement = Judgement::default();
            let field = |name: &str| body.get(name).and_then(number);
            let text = body.get("body").and_then(Value::as_str).unwrap_or_default();
            for (name, got, want) in [("line", field("line"), start), ("end_line", field("end_line"), end)] {
                if got == Some(u64::from(want)) {
                    judgement.hit();
                } else {
                    judgement.miss(format!("`{name}` is {got:?}, expected {want}"));
                }
            }
            if text == expected {
                judgement.hit();
            } else {
                judgement.miss(format!("the body differs from lines {start}..={end} on disk"));
            }
            judgement
        }),
    )
}

fn read_span_case(root: &Path, label: &'static str, first: u32, last: u32) -> Case {
    let expected = source_lines(root, READ)[first as usize - 1..last as usize].join("\n");
    Case::new(
        label,
        "code_read",
        json!({ "path": READ, "line": first, "end_line": last }),
        judge(move |body| {
            let mut judgement = Judgement::default();
            let text = body.get("body").and_then(Value::as_str).unwrap_or_default();
            if text == expected {
                judgement.hit();
            } else {
                judgement.miss(format!("lines {first}..={last} read as {text:?}, on disk {expected:?}"));
            }
            if body.get("end_line").and_then(number) != Some(u64::from(last)) {
                judgement.miss(format!("`end_line` is not {last}: {:?}", body.get("end_line")));
            }
            judgement
        }),
    )
}

fn grep_case(label: &'static str, args: Value, expected: BTreeSet<String>) -> Case {
    Case::new(
        label,
        "code_grep",
        args,
        judge(move |body| Judgement::compare(&expected, &grep_hits(body), true)),
    )
}

fn multibyte_lines(root: &Path) -> Vec<u32> {
    source_lines(root, READ)
        .iter()
        .enumerate()
        .filter(|(_, text)| text.contains('é'))
        .map(|(at, _)| at as u32 + 1)
        .collect()
}

fn symbol_cases(root: &Path) -> Vec<Case> {
    let within = line_of(root, FIND, "fn within_one_edit(");
    let rank = line_of(root, SYMS, "fn literal_rank(");
    let expand = line_of(root, READ, "fn run_expand(");
    vec![
        Case::new(
            "code_symbols:exact",
            "code_symbols",
            json!({ "name": "within_one_edit" }),
            judge(move |body| {
                let mut judgement = Judgement::default();
                let places: Vec<String> = symbol_rows(body)
                    .into_iter()
                    .map(|(path, line, _)| at(&path, line))
                    .collect();
                if places.first() == Some(&at(FIND, within)) {
                    judgement.hit();
                } else {
                    judgement.miss(format!(
                        "the exact name ranks first at {FIND}:{within}; rows {places:?}"
                    ));
                }
                symbol_places(body, "within_one_edit", &mut judgement);
                judgement
            }),
        ),
        Case::new(
            "code_symbols:kind",
            "code_symbols",
            json!({ "name": "literal_rank", "kind": "function" }),
            judge(move |body| {
                let mut judgement = Judgement::default();
                let places = symbol_places(body, "literal_rank", &mut judgement);
                let compared = Judgement::compare(&set([at(SYMS, rank)]), &places, false);
                judgement.true_positives += compared.true_positives;
                judgement.missed += compared.missed;
                judgement.notes.extend(compared.notes);
                judgement
            }),
        ),
        Case::new(
            "code_symbols:scoped",
            "code_symbols",
            json!({ "name": "run_expand", "path": OPS }),
            judge(move |body| {
                let mut judgement = Judgement::default();
                let places = symbol_places(body, "run_expand", &mut judgement);
                for place in places.iter().filter(|place| !under(place, OPS)) {
                    judgement.spurious(format!("outside the scope: {place}"));
                }
                let compared = Judgement::compare(&set([at(READ, expand)]), &places, true);
                judgement.true_positives += compared.true_positives;
                judgement.missed += compared.missed;
                judgement.spurious += compared.spurious;
                judgement.notes.extend(compared.notes);
                judgement
            }),
        ),
        Case::new(
            "code_symbols:absent",
            "code_symbols",
            json!({ "name": "zzNoSuchSymbolzz" }),
            judge(|body| {
                Judgement::compare(
                    &BTreeSet::new(),
                    &symbol_places(body, "", &mut Judgement::default()),
                    true,
                )
            }),
        ),
        Case::new(
            "code_symbols:fuzzy",
            "code_symbols",
            json!({ "name": "withinoneedit", "fuzzy": true }),
            judge(move |body| {
                let mut ignored = Judgement::default();
                let places = symbol_places(body, "", &mut ignored);
                Judgement::compare(&set([at(FIND, within)]), &places, false)
            }),
        ),
        Case::new(
            "code_symbols:paged",
            "code_symbols",
            json!({ "name": "read", "limit": 5 }),
            judge(|body| {
                let mut judgement = Judgement::default();
                let rows = symbol_rows(body).len();
                if rows == 5 {
                    judgement.hit();
                } else {
                    judgement.miss(format!("a page of 5 held {rows} rows"));
                }
                if body.get("next_cursor").is_some_and(|cursor| !cursor.is_null()) {
                    judgement.hit();
                } else {
                    judgement.miss("a full page of a common name carries a next_cursor");
                }
                judgement
            }),
        ),
    ]
}

fn read_cases(root: &Path) -> Vec<Case> {
    let mut cases = vec![
        outline_case(root),
        read_symbol_case(root),
        read_span_case(root, "code_read:span", 1, 3),
        Case::new(
            "code_read:out_of_range",
            "code_read",
            json!({ "path": READ, "line": 99_999_999 }),
            Expect::Refused,
        ),
        Case::new(
            "code_read:zero_line",
            "code_read",
            json!({ "path": READ, "line": 0, "end_line": 1 }),
            Expect::Refused,
        ),
    ];
    if let Some(&line) = multibyte_lines(root).first() {
        cases.push(read_span_case(root, "code_read:multibyte", line, line));
    }
    cases
}

fn grep_cases(root: &Path) -> Vec<Case> {
    let within = line_of(root, FIND, "fn within_one_edit(");
    let rank = line_of(root, SYMS, "fn literal_rank(");
    let without_cr = line_of(root, READ, "fn without_cr(");
    let accents = set(multibyte_lines(root).into_iter().map(|line| at(READ, line)));
    vec![
        grep_case(
            "code_grep:literal",
            json!({ "pattern": "fn within_one_edit(", "path": FIND }),
            set([at(FIND, within)]),
        ),
        grep_case(
            "code_grep:regex",
            json!({ "pattern": "fn (literal_rank|without_cr)\\(", "regex": true, "path": OPS }),
            set([at(SYMS, rank), at(READ, without_cr)]),
        ),
        grep_case("code_grep:multibyte", json!({ "pattern": "é", "path": READ }), accents),
        grep_case(
            "code_grep:absent",
            json!({ "pattern": "zzNoSuchText_q9x", "path": OPS }),
            BTreeSet::new(),
        ),
        Case::new(
            "code_grep:bad_regex",
            "code_grep",
            json!({ "pattern": "(", "regex": true }),
            Expect::Refused,
        ),
    ]
}

fn refs_cases(root: &Path) -> Vec<Case> {
    let call = line_of(root, FIND, "any(|target| within_one_edit(");
    let defined = line_of(root, FIND, "fn within_one_edit(");
    let grade = move |only_in: Option<&'static str>| {
        judge(move |body| {
            let (mut judgement, places) = grade_refs(body, only_in);
            let compared = Judgement::compare(&set([at(FIND, call)]), &places, false);
            judgement.true_positives += compared.true_positives;
            judgement.missed += compared.missed;
            judgement.notes.extend(compared.notes);
            judgement
        })
    };
    vec![
        Case::new(
            "code_refs:callers_pinned",
            "code_refs",
            json!({ "name": "within_one_edit", "path": FIND }),
            grade(Some(FIND)),
        ),
        Case::new(
            "code_refs:callers_unpinned",
            "code_refs",
            json!({ "name": "within_one_edit" }),
            grade(None),
        ),
        Case::new(
            "code_refs:definition",
            "code_refs",
            json!({ "name": "within_one_edit", "relation": "definition", "path": FIND, "line": call }),
            judge(move |body| {
                let mut judgement = Judgement::default();
                // Rust has a tree-sitter `locals` query (`intel::resolve::supports`), so the relation
                // resolves the call to the function's own definition.
                let definition = &body["definition"];
                if definition["path"] == FIND
                    && definition["name"] == "within_one_edit"
                    && definition["line"] == defined
                {
                    judgement.hit();
                } else {
                    judgement.miss(format!(
                        "expected the definition of within_one_edit at {FIND}:{defined} for the call at {FIND}:{call}; answered {body}"
                    ));
                }
                judgement
            }),
        ),
        Case::new(
            "code_refs:implementations",
            "code_refs",
            json!({ "name": "Iterator", "relation": "implementations" }),
            Expect::Answers,
        ),
        Case::new(
            "code_refs:importers",
            "code_refs",
            json!({ "relation": "importers", "path": FIND }),
            Expect::Answers,
        ),
        Case::new(
            "code_refs:cycles",
            "code_refs",
            json!({ "relation": "cycles" }),
            Expect::Answers,
        ),
        Case::new(
            "code_refs:bad_relation",
            "code_refs",
            json!({ "name": "x", "relation": "bogus" }),
            Expect::Refused,
        ),
    ]
}

fn file_cases() -> Vec<Case> {
    vec![
        Case::new(
            "find_files:exact",
            "find_files",
            json!({ "query": "code_symbols.rs" }),
            judge(|body| {
                let mut judgement = Judgement::default();
                match file_paths(body).first() {
                    Some(first) if first == SYMS => judgement.hit(),
                    other => judgement.miss(format!("the exact file name ranks first: {SYMS}; got {other:?}")),
                }
                judgement
            }),
        ),
        Case::new(
            "find_files:typo",
            "find_files",
            json!({ "query": "code_raed.rs" }),
            judge(|body| {
                let top: Vec<String> = file_paths(body).into_iter().take(3).collect();
                Judgement::compare(&set([READ.to_string()]), &set(top), false)
            }),
        ),
        Case::new(
            "find_files:scoped",
            "find_files",
            json!({ "path": OPS, "language": "rust" }),
            judge(|body| {
                let paths = file_paths(body);
                let mut judgement =
                    Judgement::compare(&set([FIND, READ, SYMS].map(str::to_string)), &set(paths.clone()), false);
                for path in paths.iter().filter(|path| !under(path, OPS)) {
                    judgement.spurious(format!("outside the scope: {path}"));
                }
                judgement
            }),
        ),
        Case::new(
            "find_files:absent_dir",
            "find_files",
            json!({ "path": "no/such/dir/" }),
            Expect::Refused,
        ),
    ]
}

fn history_cases() -> Vec<Case> {
    let answers = |label, tool, args| Case::new(label, tool, args, Expect::Answers);
    vec![
        answers("git_log:recent", "git_log", json!({ "limit": 5 })),
        answers("git_log:path", "git_log", json!({ "path": READ, "limit": 5 })),
        answers(
            "git_log:path+symbol",
            "git_log",
            json!({ "path": READ, "symbol": "cap_body", "limit": 5 }),
        ),
        answers("git_log:query", "git_log", json!({ "query": "fix", "limit": 5 })),
        answers(
            "git_blame:symbol",
            "git_blame",
            json!({ "path": READ, "symbol": "cap_body" }),
        ),
        answers(
            "git_blame:span",
            "git_blame",
            json!({ "path": READ, "line": 1, "end_line": 3 }),
        ),
        Case::new(
            "git_blame:inverted_span",
            "git_blame",
            json!({ "path": READ, "line": 5, "end_line": 2 }),
            Expect::Refused,
        ),
        answers("git_diff:status", "git_diff", json!({})),
        answers("git_diff:path", "git_diff", json!({ "path": READ })),
        answers(
            "git_diff:structural",
            "git_diff",
            json!({ "path": READ, "structural": true }),
        ),
    ]
}

fn service_cases() -> Vec<Case> {
    let answers = |label, tool, args| Case::new(label, tool, args, Expect::Answers);
    vec![
        answers("index_status", "index_status", json!({})),
        answers("index_rescan:path", "index_rescan", json!({ "paths": [READ] })).sampled(3),
        answers(
            "code_search:keyword",
            "code_search",
            json!({ "query": "clip a body at the last whole line", "lane": "keyword" }),
        ),
        answers("docs_search", "docs_search", json!({ "query": "paging budgets" })),
        answers(
            "memory_save",
            "memory_save",
            json!({ "key": "harden/verbs", "value": "verb harness probe" }),
        )
        .sampled(3),
        answers("memory_search:key", "memory_search", json!({ "key": "harden/verbs" })),
        answers(
            "memory_search:query",
            "memory_search",
            json!({ "query": "verb harness probe" }),
        ),
        answers("agent_threads", "agent_threads", json!({})),
        answers("agent_inbox:peek", "agent_inbox", json!({ "peek": true })),
    ]
}

/// The symbol the change-verification and context cases ask about: a private function defined once,
/// called from more than one place in its own file.
const CHANGED: &str = "cap_body";
/// The sections of a change-check answer that hold call sites, in the order the engine fills them.
const SITE_LISTS: [&str; 4] = ["callers", "test_callers", "other_root_callers", "unverified"];

fn text_field<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

/// The call sites of one section of a change-check answer: `(path, line, resolution)`.
fn site_rows(body: &Value, section: &str) -> Vec<(String, u64, String)> {
    body.get(section)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|row| {
            (
                text_field(row, "path").unwrap_or_default().to_string(),
                row.get("line").and_then(number).unwrap_or(0),
                text_field(row, "resolution").unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// Grade every site a change-check answer names against the source: a site whose line does not
/// mention `symbol` is a false positive. Records how many sites each section holds as
/// `sites.<section>`, and returns the `path:line` of the proven ones (every section but `unverified`).
fn grade_sites(root: &Path, body: &Value, symbol: &str, judgement: &mut Judgement) -> BTreeSet<String> {
    let mut proven = BTreeSet::new();
    for section in SITE_LISTS {
        let rows = site_rows(body, section);
        judgement.fact(format!("sites.{section}"), rows.len() as u64);
        for (path, line, _) in rows {
            let text = std::fs::read_to_string(root.join(&path))
                .ok()
                .and_then(|source| source.lines().nth((line as usize).wrapping_sub(1)).map(str::to_owned));
            match text {
                Some(text) if text.contains(symbol) => judgement.hit(),
                other => judgement.spurious(format!(
                    "{section} site {path}:{line} does not name `{symbol}`: {other:?}"
                )),
            }
            if section != "unverified" {
                proven.insert(at(&path, u32::try_from(line).unwrap_or(0)));
            }
        }
    }
    proven
}

/// The call sites of `CHANGED` that are proven, as `path:line`: its calls in non-test code of `READ`.
fn proven_calls(root: &Path) -> BTreeSet<String> {
    ["cap_body(&span.head", "cap_body(raw, full_bytes"]
        .into_iter()
        .map(|needle| at(READ, line_of(root, READ, needle)))
        .collect()
}

/// Whether `definitions` lists the definition of `CHANGED` at `line` of `READ`, and, for each row, a
/// miss when it names another file.
fn grade_definitions(body: &Value, line: u32, judgement: &mut Judgement) {
    let rows: Vec<&Value> = body
        .get("definitions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let found = rows
        .iter()
        .any(|row| text_field(row, "path") == Some(READ) && row.get("line").and_then(number) == Some(u64::from(line)));
    if found {
        judgement.hit();
    } else {
        judgement.miss(format!("no definition at {READ}:{line}; got {} rows", rows.len()));
    }
}

fn expect_verdict(body: &Value, allowed: &[&str], judgement: &mut Judgement) {
    match text_field(body, "verdict") {
        Some(verdict) if allowed.contains(&verdict) => judgement.hit(),
        other => judgement.miss(format!("verdict {other:?}, expected one of {allowed:?}")),
    }
}

fn expect_proven(proven: &BTreeSet<String>, expected: &BTreeSet<String>, judgement: &mut Judgement) {
    for site in expected {
        if proven.contains(site) {
            judgement.hit();
        } else {
            judgement.miss(format!("proven site {site} missing; found {proven:?}"));
        }
    }
}

fn safe_delete_case(root: &Path) -> Case {
    let (root, line) = (root.to_path_buf(), line_of(root, READ, "fn cap_body("));
    Case::new(
        "code_safe_delete:called",
        "code_safe_delete",
        json!({ "symbol": CHANGED }),
        judge(move |body| {
            let mut judgement = Judgement::default();
            expect_verdict(body, &["unsafe"], &mut judgement);
            grade_definitions(body, line, &mut judgement);
            let proven = grade_sites(&root, body, CHANGED, &mut judgement);
            expect_proven(&proven, &proven_calls(&root), &mut judgement);
            judgement
        }),
    )
}

fn rename_plan_case(root: &Path) -> Case {
    let (root, line) = (root.to_path_buf(), line_of(root, READ, "fn cap_body("));
    Case::new(
        "code_rename_plan:fresh_name",
        "code_rename_plan",
        json!({ "symbol": CHANGED, "new_name": "cap_body_probe_name" }),
        judge(move |body| {
            let mut judgement = Judgement::default();
            let mut edits = BTreeSet::new();
            let mut definition = false;
            for row in body.get("edits").and_then(Value::as_array).into_iter().flatten() {
                let path = text_field(row, "path").unwrap_or_default();
                let edit_line = row.get("line").and_then(number).unwrap_or(0);
                let source = source_lines(&root, path);
                match source.get((edit_line as usize).wrapping_sub(1)) {
                    Some(text) if text.contains(CHANGED) => judgement.hit(),
                    other => {
                        judgement.spurious(format!("edit {path}:{edit_line} does not name `{CHANGED}`: {other:?}"))
                    }
                }
                let role = text_field(row, "role");
                definition |= role == Some("definition") && path == READ && edit_line == u64::from(line);
                if role == Some("call") {
                    edits.insert(at(path, u32::try_from(edit_line).unwrap_or(0)));
                }
            }
            if definition {
                judgement.hit();
            } else {
                judgement.miss(format!("no definition edit at {READ}:{line}"));
            }
            expect_proven(&edits, &proven_calls(&root), &mut judgement);
            let collisions = body.get("collisions").and_then(Value::as_array).map_or(0, Vec::len);
            if collisions == 0 {
                judgement.hit();
            } else {
                judgement.spurious(format!("{collisions} collisions for a name nothing defines"));
            }
            judgement
        }),
    )
}

fn signature_check_case(root: &Path) -> Case {
    let (root, line) = (root.to_path_buf(), line_of(root, READ, "fn cap_body("));
    Case::new(
        "code_signature_check:breaking",
        "code_signature_check",
        json!({
            "symbol": CHANGED,
            "new_signature": "fn cap_body(head: &[u8], bytes: usize, line: u32, extra: bool) -> (String, bool, u32)",
        }),
        judge(move |body| {
            let mut judgement = Judgement::default();
            expect_verdict(body, &["breaking"], &mut judgement);
            grade_definitions(body, line, &mut judgement);
            let changed = body
                .get("definitions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .all(|row| row.get("changed").and_then(Value::as_bool) == Some(true));
            if changed {
                judgement.hit();
            } else {
                judgement.miss("a definition is reported unchanged for a different signature");
            }
            let proven = grade_sites(&root, body, CHANGED, &mut judgement);
            expect_proven(&proven, &proven_calls(&root), &mut judgement);
            judgement
        }),
    )
}

fn context_case(root: &Path) -> Case {
    let line = line_of(root, READ, "fn cap_body(");
    Case::new(
        "code_context:symbol",
        "code_context",
        json!({ "symbol": CHANGED, "token_budget": 3000 }),
        judge(move |body| {
            let mut judgement = Judgement::default();
            let items = body.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            let seed = items.iter().find(|item| text_field(item, "role") == Some("seed"));
            match seed {
                Some(item)
                    if text_field(item, "path") == Some(READ)
                        && item.get("line").and_then(number) == Some(u64::from(line)) =>
                {
                    judgement.hit();
                }
                other => judgement.miss(format!("the seed is not {READ}:{line}: {other:?}")),
            }
            let tokens = body.get("tokens").and_then(number).unwrap_or(0);
            let budget = body.get("token_budget").and_then(number).unwrap_or(0);
            if tokens > 0 && tokens <= budget {
                judgement.hit();
            } else {
                judgement.miss(format!("the pack spends {tokens} tokens of a {budget} budget"));
            }
            judgement.fact("items", items.len() as u64);
            judgement.fact("tokens", tokens);
            judgement
        }),
    )
}

/// The CLI-only verbs: answered by a CLI session, off `tools/list` (see `CLI_TOOLS`).
fn cli_cases(root: &Path) -> Vec<Case> {
    vec![
        safe_delete_case(root),
        Case::new(
            "code_safe_delete:unknown",
            "code_safe_delete",
            json!({ "symbol": "no_such_symbol_anywhere" }),
            Expect::Refused,
        ),
        rename_plan_case(root),
        Case::new(
            "code_rename_plan:same_name",
            "code_rename_plan",
            json!({ "symbol": CHANGED, "new_name": CHANGED }),
            Expect::Refused,
        ),
        Case::new(
            "code_rename_plan:bad_name",
            "code_rename_plan",
            json!({ "symbol": CHANGED, "new_name": "a b" }),
            Expect::Refused,
        ),
        signature_check_case(root),
        Case::new(
            "code_signature_check:empty",
            "code_signature_check",
            json!({ "symbol": CHANGED, "new_signature": "  " }),
            Expect::Refused,
        ),
        Case::new(
            "code_signature_check:unknown",
            "code_signature_check",
            json!({ "symbol": "no_such_symbol_anywhere", "new_signature": "fn x()" }),
            Expect::Refused,
        ),
        context_case(root),
        Case::new(
            "code_context:estimate",
            "code_context",
            json!({ "symbol": CHANGED, "estimate": true }),
            Expect::Answers,
        ),
        Case::new(
            "code_context:empty",
            "code_context",
            json!({ "task": "" }),
            Expect::Refused,
        ),
    ]
}

/// Every golden query, for the checkout at `root`.
pub fn table(root: &Path) -> Vec<Case> {
    let mut cases = symbol_cases(root);
    cases.extend(read_cases(root));
    cases.extend(grep_cases(root));
    cases.extend(refs_cases(root));
    cases.extend(file_cases());
    cases.extend(history_cases());
    cases.extend(service_cases());
    cases.extend(cli_cases(root));
    cases
}
