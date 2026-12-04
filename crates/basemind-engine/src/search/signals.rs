//! Pure-signal rerank of fused `code_search` hits.
//!
//! Each signal is a pure function of a hit's path and symbol kind that answers a number of rank
//! positions: positive moves the hit up, negative moves it down. Rank positions, not scores, are
//! the unit because the lanes' scores (RRF, BM25, distance) share no scale. [`rerank`] adds a
//! hit's signals to its fused position and sorts stably on the result, so a hit no signal touches
//! keeps its place relative to the others and nothing is dropped.
//!
//! The stage is off by default (`[code_search.signal_rerank] enabled`); whether a signal is
//! admitted is decided by `admin eval`, not here. The call-graph signal (in-degree over resolved
//! edges, [`super::graph_signals`]) is a pure function of caller counts the stage does not read from
//! the index yet, so it contributes zero until a caller supplies them.

use serde::{Deserialize, Serialize};

/// Rank positions a definition (a named function, type or other symbol chunk) moves up.
pub const DEFINITION_BONUS: f32 = 2.0;
/// Rank positions a test path moves down.
pub const TEST_PENALTY: f32 = 3.0;
/// Rank positions a generated path moves down.
pub const GENERATED_PENALTY: f32 = 5.0;
/// Rank positions a vendored path moves down.
pub const VENDORED_PENALTY: f32 = 5.0;
/// Directory depth up to which a path is not penalised for being deep.
pub const FREE_DEPTH: usize = 4;
/// Rank positions each directory level past [`FREE_DEPTH`] moves a hit down.
pub const DEPTH_PENALTY_PER_LEVEL: f32 = 0.5;
/// Most rank positions the depth penalty moves a hit down.
pub const MAX_DEPTH_PENALTY: f32 = 3.0;

/// Symbol kinds that define a named thing; a chunk of another kind (`module`, empty) is context.
const DEFINITION_KINDS: &[&str] = &[
    "function",
    "method",
    "class",
    "struct",
    "enum",
    "interface",
    "trait",
    "type",
    "const",
    "macro",
    "route",
];

/// Directory names that hold tests, fixtures or mocks.
const TEST_DIRS: &[&str] = &[
    "tests",
    "test",
    "__tests__",
    "e2e",
    "mocks",
    "__mocks__",
    "fixtures",
    "__fixtures__",
    "testdata",
    "test_data",
    "testing",
    "__snapshots__",
];

/// Directory names that hold generated code.
const GENERATED_DIRS: &[&str] = &["generated", "__generated__", "gen", "_generated"];

/// File-name fragments of generated code.
const GENERATED_MARKERS: &[&str] = &[
    ".generated.",
    "_generated.",
    ".pb.",
    "_pb2.",
    ".min.",
    ".g.dart",
    ".gen.",
    "_gen.",
];

/// Directory names that hold vendored or installed third-party code.
const VENDORED_DIRS: &[&str] = &[
    "vendor",
    "vendored",
    "node_modules",
    "third_party",
    "thirdparty",
    "site-packages",
    ".venv",
    "bower_components",
];

/// What each signal contributed to a hit's position, in rank positions. A zero field means the
/// signal did not apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SignalContribution {
    pub definition: f32,
    pub test: f32,
    pub generated: f32,
    pub vendored: f32,
    pub depth: f32,
    /// Rank positions the in-degree over resolved call edges moved the hit up
    /// ([`super::graph_signals`]); zero until the caller counts are supplied.
    #[serde(default)]
    pub in_degree: f32,
}

impl SignalContribution {
    /// The signals of a hit at `path` whose chunk is of `kind`.
    pub fn of(path: &str, kind: &str) -> Self {
        Self {
            definition: definition_bias(kind),
            test: test_demotion(path),
            generated: generated_demotion(path),
            vendored: vendored_demotion(path),
            depth: depth_penalty(path),
            in_degree: 0.0,
        }
    }

    /// These signals with the in-degree signal of a definition called as `counts`.
    pub fn with_callers(mut self, counts: super::graph_signals::CallerCounts) -> Self {
        self.in_degree = super::graph_signals::in_degree_bonus(counts);
        self
    }

    /// Rank positions the signals together move the hit up (negative: down).
    pub fn total(&self) -> f32 {
        self.definition + self.test + self.generated + self.vendored + self.depth + self.in_degree
    }
}

/// The directory segments of `path`, without the file name.
fn directories(path: &str) -> impl Iterator<Item = &str> {
    let mut parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    parts.pop();
    parts.into_iter()
}

/// The file name of `path`, lowercased.
fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase()
}

/// [`DEFINITION_BONUS`] for a chunk of a definition kind, else zero.
pub fn definition_bias(kind: &str) -> f32 {
    if DEFINITION_KINDS.contains(&kind) {
        DEFINITION_BONUS
    } else {
        0.0
    }
}

/// Minus [`TEST_PENALTY`] for a path under a test directory or named like a test file, else zero.
pub fn test_demotion(path: &str) -> f32 {
    if is_test_path(path) { -TEST_PENALTY } else { 0.0 }
}

/// Minus [`GENERATED_PENALTY`] for a generated path, else zero.
pub fn generated_demotion(path: &str) -> f32 {
    if is_generated_path(path) {
        -GENERATED_PENALTY
    } else {
        0.0
    }
}

/// Minus [`VENDORED_PENALTY`] for a vendored path, else zero.
pub fn vendored_demotion(path: &str) -> f32 {
    if is_vendored_path(path) { -VENDORED_PENALTY } else { 0.0 }
}

/// Minus [`DEPTH_PENALTY_PER_LEVEL`] for each directory level past [`FREE_DEPTH`], at most
/// [`MAX_DEPTH_PENALTY`]; zero for a shallow path.
pub fn depth_penalty(path: &str) -> f32 {
    let levels = directories(path).count().saturating_sub(FREE_DEPTH);
    -(levels as f32 * DEPTH_PENALTY_PER_LEVEL).min(MAX_DEPTH_PENALTY)
}

fn is_test_path(path: &str) -> bool {
    if directories(path).any(|dir| TEST_DIRS.contains(&dir.to_ascii_lowercase().as_str())) {
        return true;
    }
    let name = file_name(path);
    let stem = name.split('.').next().unwrap_or(&name);
    stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || name == "conftest.py"
        || name.contains(".test.")
        || name.contains(".spec.")
}

fn is_generated_path(path: &str) -> bool {
    directories(path).any(|dir| GENERATED_DIRS.contains(&dir.to_ascii_lowercase().as_str())) || {
        let name = file_name(path);
        GENERATED_MARKERS.iter().any(|marker| name.contains(marker))
    }
}

fn is_vendored_path(path: &str) -> bool {
    directories(path).any(|dir| VENDORED_DIRS.contains(&dir.to_ascii_lowercase().as_str()))
}

/// The new order of hits whose [`SignalContribution::total`]s are `totals`, in fused order, as
/// indices into `totals`: a stable sort on `position - total`, so ties keep the fused order.
pub fn reordered(totals: &[f32]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..totals.len()).collect();
    order.sort_by(|&a, &b| {
        let key_a = a as f32 - totals[a];
        let key_b = b as f32 - totals[b];
        key_a.total_cmp(&key_b)
    });
    order
}

#[cfg(test)]
#[path = "signals_tests.rs"]
mod tests;
