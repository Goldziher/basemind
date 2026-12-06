//! `basemind code tests` and `basemind code untested`: the test files that reach a file, a symbol
//! or a change, and the symbols no test file reaches. Both read what `code impact` already knows:
//! its test bucket (every impacted file whose path marks a test) for `tests`, the import graph
//! walked from every test file for `untested`. Each reach carries the grade of its weakest edge, so
//! a name-only call site is never presented as a proven one.

use std::path::Path;
use std::time::Instant;

use ahash::AHashSet;

use crate::config::PathRoles;
use crate::engine::error::EngineError;
use crate::engine::import_graph::{DEPTH_MAX, Direction, ImportGraph, NodeId, Tiers, import_graph};
use crate::engine::timing::elapsed_us;
use crate::engine::types::code::kind_to_str;
use crate::engine::types::graph::{ImpactBucket, ImpactParams, ImpactResponse};
use crate::engine::types::tests_reach::{
    CodeTestsParams, TestHit, TestsResponse, UntestedParams, UntestedResponse, UntestedSymbol,
};
use crate::engine::workspace::Workspace;
use crate::extract::SymbolKind;
use crate::path::RelPath;
use crate::upgrade_plan::shell_quote;

use super::graph_report::notes;
use super::impact_order::bucket_of;

/// Symbols `code untested` lists when the request names no limit.
const UNTESTED_LIMIT_DEFAULT: u32 = 100;
/// The most symbols `code untested` lists.
const UNTESTED_LIMIT_MAX: u32 = 10_000;

/// What `code untested` says about its notion of reach, whatever the repository.
const FILE_REACH_NOTE: &str = "reach is judged per file through imports: a symbol counts as tested when a test \
                               file imports its file, directly or through other files, and `fan_in` counts the \
                               files importing its file; unit tests inside a source file are not told apart";
/// The note of a repository with no test file in the graph.
const NO_TESTS_NOTE: &str = "no test file has a resolved import, so every production file is untested";

/// The JS and TS test runner the repository's `package.json` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsRunner {
    Vitest,
    Jest,
    Npm,
}

impl JsRunner {
    /// The runner the root `package.json` mentions; a missing or unreadable manifest names none.
    fn detect(root: &Path) -> Self {
        let manifest = std::fs::read_to_string(root.join("package.json")).unwrap_or_default();
        if manifest.contains("\"vitest\"") {
            Self::Vitest
        } else if manifest.contains("\"jest\"") {
            Self::Jest
        } else {
            Self::Npm
        }
    }
}

/// The framework of a test file and a command that runs it, from its extension and place.
fn run_hint(path: &RelPath, js: JsRunner) -> Option<(&'static str, String)> {
    let text = path.as_str().filter(|text| !text.contains(char::is_whitespace))?;
    let (dir, name) = text.rsplit_once('/').unwrap_or(("", text));
    let (stem, extension) = name.rsplit_once('.')?;
    let arg = shell_quote(text);
    match extension {
        "rs" if dir == "tests" || dir.ends_with("/tests") => {
            Some(("cargo", format!("cargo test --test {}", shell_quote(stem))))
        }
        "rs" => Some(("cargo", "cargo test".to_string())),
        "py" => Some(("pytest", format!("pytest {arg}"))),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => Some(match js {
            JsRunner::Vitest => ("vitest", format!("npx vitest run {arg}")),
            JsRunner::Jest => ("jest", format!("npx jest {arg}")),
            JsRunner::Npm => ("npm", "npm test".to_string()),
        }),
        "go" if dir.is_empty() => Some(("go", "go test .".to_string())),
        "go" => Some(("go", format!("go test {}", shell_quote(&format!("./{dir}"))))),
        "rb" => Some(("rspec", format!("bundle exec rspec {arg}"))),
        _ => None,
    }
}

/// How sure a grade is that the edge is real: a resolved binding beats a name match.
fn strength(grade: &str) -> u8 {
    match grade {
        "same_file" => 3,
        "imported" => 2,
        "path_match" => 1,
        _ => 0,
    }
}

/// How `path` reaches the targets by its best route, and the weakest edge on it. An import route
/// is made of resolved file edges (`imported`); a call route is as weak as its site's resolution,
/// since a site is followed only over proven edges.
fn route_of(path: &RelPath, impact: &ImpactResponse) -> (String, String) {
    let by_import = impact
        .affected
        .iter()
        .any(|hit| &hit.path == path)
        .then_some(("import".to_string(), "imported".to_string()));
    let by_call = impact
        .callers
        .iter()
        .filter(|caller| &caller.path == path)
        .map(|caller| ("call".to_string(), caller.resolution.clone()))
        .max_by_key(|(_, grade)| strength(grade));
    // `max_by_key` keeps the last of equal routes: the import route wins a tie.
    by_call
        .into_iter()
        .chain(by_import)
        .max_by_key(|(_, grade)| strength(grade))
        .unwrap_or(("import".to_string(), "imported".to_string()))
}

/// The file stem of `path`: its name up to the first dot, lower case.
fn stem_of(path: &RelPath) -> String {
    let text = path.to_str_lossy();
    let name = text.rsplit('/').next().unwrap_or(&text);
    name.split('.').next().unwrap_or(name).to_lowercase()
}

/// The stem a test file's name is built on: `test_foo`, `foo_test`, `foo_tests`, `foo_spec`,
/// `footest` and `foo` (of `foo.test.ts`) all name `foo`.
fn tested_stem(test: &RelPath) -> String {
    let stem = stem_of(test);
    let stem = stem.strip_prefix("test_").unwrap_or(&stem);
    ["_tests", "_test", "_spec", "tests", "test"]
        .iter()
        .find_map(|suffix| stem.strip_suffix(suffix).filter(|rest| !rest.is_empty()))
        .unwrap_or(stem)
        .trim_end_matches('_')
        .to_string()
}

/// The note `code tests` adds when history cannot supply `co_change` evidence.
const NO_CO_CHANGE_NOTE: &str = "co_change evidence is unavailable: no git-history index answers for HEAD (a \
                                 workspace without a git repository, or an index not built yet), so a test is \
                                 listed only for the routes the import graph and its call sites prove";

/// The evidence that ties the test file `path` to the targets of `impact`.
fn evidence_of(path: &RelPath, impact: &ImpactResponse, co_changed: Option<&AHashSet<RelPath>>) -> Vec<&'static str> {
    let mut evidence = Vec::new();
    if impact.affected.iter().any(|hit| &hit.path == path) {
        evidence.push("import");
    }
    if impact.callers.iter().any(|caller| &caller.path == path) {
        evidence.push("name_call");
    }
    if co_changed.is_some_and(|files| files.contains(path)) {
        evidence.push("co_change");
    }
    let tested = tested_stem(path);
    if impact.targets.iter().any(|target| stem_of(target) == tested) {
        evidence.push("name_convention");
    }
    evidence
}

/// The files that changed in a commit with one of the impact's targets, and the note to add when the
/// git-history index cannot answer. Both are `None` when no test file is listed: no evidence is owed.
fn co_change_evidence(ws: &Workspace, impact: &ImpactResponse) -> (Option<AHashSet<RelPath>>, Option<String>) {
    let has_tests = impact
        .order
        .iter()
        .any(|step| step.depth > 0 && step.bucket == ImpactBucket::Test);
    if !has_tests || impact.targets.is_empty() {
        return (None, None);
    }
    match crate::engine::git::cochange::co_changed_with(ws, &impact.targets) {
        Some(files) => (Some(files), None),
        None => (None, Some(NO_CO_CHANGE_NOTE.to_string())),
    }
}

/// The test files among the impacted files of `impact`, nearest first, with their route and run hint.
fn tests_of(impact: ImpactResponse, js: JsRunner, co_changed: Option<&AHashSet<RelPath>>) -> TestsResponse {
    let tests: Vec<TestHit> = impact
        .order
        .iter()
        .filter(|step| step.depth > 0 && step.bucket == ImpactBucket::Test)
        .map(|step| {
            let (reached_by, grade) = route_of(&step.path, &impact);
            let hint = run_hint(&step.path, js);
            TestHit {
                path: step.path.clone(),
                depth: step.depth,
                reached_by: (reached_by).to_string(),
                grade: (grade).to_string(),
                evidence: (evidence_of(&step.path, &impact, co_changed))
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                framework: (hint.as_ref().map(|(framework, _)| *framework)).map(str::to_string),
                run: hint.map(|(_, command)| command),
            }
        })
        .collect();
    let mut run: Vec<String> = Vec::new();
    for command in tests.iter().filter_map(|test| test.run.as_ref()) {
        if !run.contains(command) {
            run.push(command.clone());
        }
    }
    TestsResponse {
        target: impact.target,
        targets: impact.targets,
        test_files: tests.len(),
        tests,
        run,
        truncated: impact.truncated || impact.callers_truncated_reason.is_some(),
        truncated_reason: impact.truncated_reason.or(impact.callers_truncated_reason),
        coverage: impact.coverage,
        notes: impact.notes,
        notice: impact.notice,
        elapsed_us: 0,
    }
}

/// The files the import graph reaches from every test file, and the fan-in of each file.
struct TestReach<'g> {
    graph: &'g ImportGraph,
    reached: Vec<bool>,
    test_files: usize,
}

impl<'g> TestReach<'g> {
    fn of(graph: &'g ImportGraph, roles: &PathRoles) -> Self {
        let roots: Vec<NodeId> = (0..graph.len())
            .filter_map(|at| NodeId::try_from(at).ok())
            .filter(|&node| bucket_of(graph.path(node), roles) == ImpactBucket::Test)
            .collect();
        Self {
            graph,
            reached: graph.reachable(&roots, Direction::Dependencies, Tiers::RUNTIME),
            test_files: roots.len(),
        }
    }

    /// Whether a test file reaches `path`, and how many files import it.
    fn of_file(&self, path: &RelPath) -> (bool, usize) {
        match self.graph.node(&path.to_str_lossy()) {
            Some(node) => (
                self.reached.get(node as usize).copied().unwrap_or(false),
                self.graph.in_degree(node, Tiers::RUNTIME),
            ),
            None => (false, 0),
        }
    }
}

/// Whether `path` is a file `code untested` judges: the repository's own production code.
fn is_production_code(path: &RelPath, language: &str, roles: &PathRoles) -> bool {
    !path.is_external()
        && !path.as_bytes().starts_with(b".basemind/")
        && !crate::lang::is_non_code(language)
        && bucket_of(path, roles) == ImpactBucket::Prod
}

/// Whether `path` is the `scope` file or lies under the `scope` directory; every path when none.
fn in_scope(path: &RelPath, scope: Option<&str>) -> bool {
    scope.is_none_or(|scope| {
        path.as_str().is_some_and(|text| {
            scope.is_empty() || text == scope || text.strip_prefix(scope).is_some_and(|rest| rest.starts_with('/'))
        })
    })
}

/// The kinds of symbol a test is expected to exercise.
fn is_testable(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Function
            | SymbolKind::Method
            | SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Class
            | SymbolKind::Interface
            | SymbolKind::Trait
    )
}

fn untested_limit(limit: Option<u32>) -> Result<usize, EngineError> {
    match limit {
        None => Ok(UNTESTED_LIMIT_DEFAULT as usize),
        Some(limit) if (1..=UNTESTED_LIMIT_MAX).contains(&limit) => Ok(limit as usize),
        Some(_) => Err(EngineError::invalid_argument(format!(
            "`code untested`: `limit` is 1 to {UNTESTED_LIMIT_MAX}"
        ))),
    }
}

impl Workspace {
    /// `basemind code tests`: the test files that reach a file, a symbol or a change through
    /// imports and call sites, each with the grade of its weakest edge and a command that runs it.
    /// The walk goes as deep as `code impact` allows unless `depth` says less.
    pub fn code_tests(&self, p: CodeTestsParams) -> Result<TestsResponse, EngineError> {
        let started = Instant::now();
        let p = p.0;
        let params = ImpactParams {
            depth: Some(p.depth.unwrap_or(DEPTH_MAX)),
            ..p
        };
        let impact = self.code_impact(params)?;
        let (co_changed, co_change_note) = co_change_evidence(self, &impact);
        let mut response = tests_of(impact, JsRunner::detect(&self.root), co_changed.as_ref());
        if let Some(note) = co_change_note {
            response.notes.push(note);
        }
        response.elapsed_us = elapsed_us(started);
        Ok(response)
    }

    /// `basemind code untested`: the symbols of production files no test file reaches through the
    /// import graph, the most imported first.
    pub fn code_untested(&self, p: UntestedParams) -> Result<UntestedResponse, EngineError> {
        let started = Instant::now();
        let limit = untested_limit(p.limit)?;
        let scope = p.path.as_deref().map(|path| path.trim_end_matches('/'));
        let graph = import_graph(self)?;
        self.wait_map_ready();
        let cache = self.cache.load_full();
        let roles = PathRoles::from_scan(&self.config.scan);
        let reach = TestReach::of(&graph, &roles);
        let (mut tested_files, mut untested_files) = (0, 0);
        let mut symbols: Vec<UntestedSymbol> = Vec::new();
        cache.for_each(|path, l1| {
            if !is_production_code(path, &l1.language, &roles) || !in_scope(path, scope) {
                return;
            }
            let (tested, fan_in) = reach.of_file(path);
            if tested {
                tested_files += 1;
                return;
            }
            untested_files += 1;
            symbols.extend(
                l1.symbols
                    .iter()
                    .filter(|symbol| is_testable(symbol.kind))
                    .map(|symbol| UntestedSymbol {
                        name: symbol.name.clone(),
                        kind: (kind_to_str(symbol.kind)).to_string(),
                        path: path.clone(),
                        line: symbol.start_row + 1,
                        fan_in,
                    }),
            );
        });
        symbols.sort_by(|a, b| {
            b.fan_in
                .cmp(&a.fan_in)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.line.cmp(&b.line))
        });
        let untested_symbols = symbols.len();
        symbols.truncate(limit);
        let mut notes = notes(&graph);
        notes.push(FILE_REACH_NOTE.to_string());
        if reach.test_files == 0 {
            notes.push(NO_TESTS_NOTE.to_string());
        }
        Ok(UntestedResponse {
            tested_files,
            untested_files,
            untested_symbols,
            truncated: untested_symbols > symbols.len(),
            symbols,
            coverage: super::graph_report::coverage(&graph),
            notes,
            notice: self.lifecycle_notice(),
            elapsed_us: elapsed_us(started),
        })
    }
}

#[cfg(test)]
#[path = "tests_reach_tests.rs"]
mod tests;
