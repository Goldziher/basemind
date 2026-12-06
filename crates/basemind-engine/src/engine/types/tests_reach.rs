//! Request and answer of `basemind code tests` and `basemind code untested`. CLI-only (ADR-0047
//! decision 1): these types never reach `tools/list`, so their docs are for the reader of the code,
//! not an agent's schema. `code tests` takes [`super::graph::ImpactParams`].

use serde::{Deserialize, Serialize};

use super::LifecycleNotice;
use super::graph::GraphCoverage;
use crate::path::RelPath;

/// `basemind code tests`: the same target a `code impact` takes (a symbol, a file, the paths in a
/// change), answered with the test files that reach it. A distinct type from `ImpactParams` because
/// the operation table is keyed by parameter type: one params type runs one operation.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(transparent)]
pub struct CodeTestsParams(pub super::graph::ImpactParams);

/// One test file that reaches the target.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct TestHit {
    pub path: RelPath,
    /// Hops from the nearest target, by import or call.
    pub depth: u8,
    /// How the test reaches the target by its best route: `import` (file-level import edges) or
    /// `call` (call sites).
    pub reached_by: String,
    /// The weakest edge on that route: `imported` for an import route; for a call route the
    /// resolution of the weakest site, one of `same_file`, `imported`, `path_match`, `name_only`.
    /// Only a proven (`same_file` or `imported`) route is a sure reach.
    pub grade: String,
    /// Every kind of evidence that ties the file to the target: `import` (a resolved import route),
    /// `name_call` (a call site naming the target), `co_change` (a commit in the git-history window
    /// changed this test file and a target together) and `name_convention` (the file is named after
    /// the target's file, as `foo_test.rs`, `test_foo.py`, `foo.test.ts` or `FooTest.java` are for
    /// `foo`). `co_change` appears only when the git-history index answers for HEAD.
    pub evidence: Vec<String>,
    /// The test framework the file's language and the repository's manifests point to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    /// A command that runs this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

/// The answer of `basemind code tests`.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct TestsResponse {
    /// What named the target: `file`, `symbol` or `diff`.
    pub target: String,
    pub targets: Vec<RelPath>,
    /// The test files that reach a target, nearest first.
    pub tests: Vec<TestHit>,
    pub test_files: usize,
    /// The distinct commands that run `tests`, in order.
    pub run: Vec<String>,
    /// More files lay beyond the walk's bound.
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    pub coverage: GraphCoverage,
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
    pub elapsed_us: u64,
}

/// `basemind code untested`: the symbols no test file reaches through the import graph.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UntestedParams {
    /// Only symbols in a file at this path or under this directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Symbols listed (default 100, at most 10,000); the counts cover the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// One symbol no test reaches.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct UntestedSymbol {
    pub name: String,
    pub kind: String,
    pub path: RelPath,
    /// 1-based line of the definition.
    pub line: u32,
    /// Files importing the symbol's file.
    pub fan_in: usize,
}

/// The answer of `basemind code untested`.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[non_exhaustive]
pub struct UntestedResponse {
    /// Production files a test file reaches by imports.
    pub tested_files: usize,
    /// Production files no test file reaches.
    pub untested_files: usize,
    /// Symbols in the untested files, before `limit`.
    pub untested_symbols: usize,
    /// The symbols, highest fan-in first, then by path and line.
    pub symbols: Vec<UntestedSymbol>,
    pub truncated: bool,
    pub coverage: GraphCoverage,
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<LifecycleNotice>,
    pub elapsed_us: u64,
}
