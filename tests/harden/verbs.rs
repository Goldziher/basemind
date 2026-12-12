//! The verb pass of the hardening harness: a table of golden queries per tool, run against this
//! repository's own index.
//!
//! Each case names a tool, its arguments and what the answer must be. A golden holds paths and
//! symbols, never line numbers: the expected lines are read from the files on disk when the table is
//! built, so an edit that moves a definition moves the expectation with it, while a verb that points
//! at the wrong line, or a body or span that ends on the wrong one, fails. A case judges its first
//! answer (true positives, misses and, for a closed answer, false positives), then times repeated
//! calls for p50 and p95. `code_refs` cases also record how many call sites each resolution class got
//! and how many a name match alone found where a pinned definition resolves them.
//!
//! Run through `scripts/harden.sh` with `BASEMIND_HARDEN_VERBS=1`; the NDJSON it writes is compared with
//! `benchmarks/harden-baselines.json` by `scripts/harden_baseline.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::ServiceHandle;

#[path = "verbs_cases.rs"]
mod cases;
#[path = "robustness.rs"]
mod robustness;
#[cfg(test)]
#[path = "verbs_tests.rs"]
mod tests;

/// Timed calls after the one that is judged.
const SAMPLES: usize = 15;

/// Resolution classes `code_refs` grades a call site with.
const RESOLUTIONS: [&str; 8] = [
    "same_file",
    "imported",
    "scope_resolved",
    "elsewhere",
    "name_only",
    "external",
    "path_match",
    "name_unique",
];

/// What a case found: counts for the false-positive and false-negative tally, the notes that say what
/// was wrong, and measurements a case wants recorded beside them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Judgement {
    pub true_positives: u32,
    pub missed: u32,
    pub spurious: u32,
    pub notes: Vec<String>,
    pub facts: BTreeMap<String, u64>,
}

impl Judgement {
    /// Whether the answer was wrong.
    pub fn failed(&self) -> bool {
        self.missed > 0 || self.spurious > 0 || !self.notes.is_empty()
    }

    /// One expectation met.
    pub fn hit(&mut self) {
        self.true_positives += 1;
    }

    /// One expectation missed, with what was found instead.
    pub fn miss(&mut self, note: impl Into<String>) {
        self.missed += 1;
        self.notes.push(note.into());
    }

    /// One row that should not be there.
    pub fn spurious(&mut self, note: impl Into<String>) {
        self.spurious += 1;
        self.notes.push(note.into());
    }

    /// Record a measurement.
    pub fn fact(&mut self, name: impl Into<String>, value: u64) {
        self.facts.insert(name.into(), value);
    }

    /// `expected` against `found`: what is missing, and, for a `closed` answer, what is extra.
    pub fn compare(expected: &BTreeSet<String>, found: &BTreeSet<String>, closed: bool) -> Self {
        let mut judgement = Self::default();
        for item in expected {
            if found.contains(item) {
                judgement.hit();
            } else {
                judgement.miss(format!("missing {item}; found {found:?}"));
            }
        }
        if closed {
            for item in found.difference(expected) {
                judgement.spurious(format!("unexpected {item}"));
            }
        }
        judgement
    }
}

/// What a case demands of the answer.
pub enum Expect {
    /// The call answers; only its latency is recorded.
    Answers,
    /// The call is refused with an error.
    Refused,
    /// The decoded answer is judged.
    Judge(Box<dyn Fn(&Value) -> Judgement>),
}

/// One golden query.
pub struct Case {
    /// The row the case is recorded under: `tool:case`.
    pub label: &'static str,
    pub tool: &'static str,
    pub args: Value,
    pub expect: Expect,
    /// Timed calls after the judged one.
    pub samples: usize,
}

impl Case {
    pub fn new(label: &'static str, tool: &'static str, args: Value, expect: Expect) -> Self {
        Self {
            label,
            tool,
            args,
            expect,
            samples: SAMPLES,
        }
    }

    /// Fewer timed calls, for a verb that writes.
    pub fn sampled(mut self, samples: usize) -> Self {
        self.samples = samples;
        self
    }
}

/// How a case ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    /// The tool is feature-gated off or served by the daemon: not a defect.
    Skipped,
}

/// One case's line of the NDJSON record.
#[derive(Debug, serde::Serialize)]
pub struct VerbRecord {
    pub label: String,
    pub tool: String,
    pub status: Status,
    pub calls: usize,
    pub p50_us: u128,
    pub p95_us: u128,
    pub true_positives: u32,
    pub missed: u32,
    pub spurious: u32,
    pub notes: Vec<String>,
    pub facts: BTreeMap<String, u64>,
}

/// The answer to one call.
struct Answer {
    body: Option<Value>,
    error: String,
    elapsed: Duration,
}

async fn invoke(svc: &ServiceHandle, tool: &'static str, args: &Value) -> Answer {
    let started = Instant::now();
    let outcome = tokio::time::timeout(super::TOOL_TIMEOUT, svc.call_tool(super::call_params(tool, args))).await;
    let elapsed = started.elapsed();
    match outcome {
        Err(_) => Answer {
            body: None,
            error: format!("timeout after {:?}", super::TOOL_TIMEOUT),
            elapsed,
        },
        Ok(Err(error)) => Answer {
            body: None,
            error: format!("rmcp error: {error}"),
            elapsed,
        },
        Ok(Ok(result)) => {
            let body = super::canary_body(&result);
            let error = if body.is_some() {
                String::new()
            } else {
                super::error_detail(&result)
            };
            Answer { body, error, elapsed }
        }
    }
}

/// The value at the nearest rank `pct` of `sorted` (ascending), 0 for no samples.
pub fn percentile(sorted: &[u128], pct: usize) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (pct * sorted.len()).div_ceil(100).max(1);
    sorted[rank.min(sorted.len()) - 1]
}

/// The verdict on a case's first answer: its status and what it found.
fn judge(case: &Case, first: &Answer) -> (Status, Judgement) {
    let mut judgement = Judgement::default();
    match (&first.body, &case.expect) {
        (None, _) if super::tolerated_failure(case.tool, &first.error) => return (Status::Skipped, judgement),
        (None, Expect::Refused) => judgement.hit(),
        (None, _) => judgement.miss(format!("the call failed: {}", first.error)),
        (Some(_), Expect::Refused) => judgement.spurious("expected a refusal, got an answer"),
        (Some(_), Expect::Answers) => judgement.hit(),
        (Some(body), Expect::Judge(check)) => judgement = check(body),
    }
    let status = if judgement.failed() { Status::Fail } else { Status::Pass };
    (status, judgement)
}

async fn run_case(svc: &ServiceHandle, case: &Case) -> VerbRecord {
    let first = invoke(svc, case.tool, &case.args).await;
    let (status, judgement) = judge(case, &first);
    let mut micros: Vec<u128> = Vec::new();
    if status != Status::Skipped {
        micros.push(first.elapsed.as_micros());
        for _ in 0..case.samples {
            micros.push(invoke(svc, case.tool, &case.args).await.elapsed.as_micros());
        }
        micros.sort_unstable();
    }
    VerbRecord {
        label: case.label.to_string(),
        tool: case.tool.to_string(),
        status,
        calls: micros.len(),
        p50_us: percentile(&micros, 50),
        p95_us: percentile(&micros, 95),
        true_positives: judgement.true_positives,
        missed: judgement.missed,
        spurious: judgement.spurious,
        notes: judgement.notes,
        facts: judgement.facts,
    }
}

/// The `code_refs` rows of the pinned and the unpinned call that answer the same question.
const UNPINNED: &str = "code_refs:callers_unpinned";
const PINNED: &str = "code_refs:callers_pinned";

/// Call sites an unpinned `code_refs` leaves at `name_only` that the pinned call grades with a
/// resolution class: a scoped answer exists, and an agent that passes `path` gets it. Recorded as the
/// `name_only_fallbacks` fact of the unpinned row and returned.
pub fn flag_name_only_fallbacks(records: &mut [VerbRecord]) -> u64 {
    let fact = |records: &[VerbRecord], label: &str, key: &str| {
        records
            .iter()
            .find(|record| record.label == label)
            .and_then(|record| record.facts.get(key).copied())
            .unwrap_or(0)
    };
    let unpinned = fact(records, UNPINNED, "resolution.name_only");
    let graded: u64 = RESOLUTIONS
        .iter()
        .filter(|class| **class != "name_only")
        .map(|class| fact(records, PINNED, &format!("resolution.{class}")))
        .sum();
    let fallbacks = if graded > 0 { unpinned } else { 0 };
    if let Some(record) = records.iter_mut().find(|record| record.label == UNPINNED) {
        record.facts.insert("name_only_fallbacks".to_string(), fallbacks);
    }
    fallbacks
}

fn append_verbs(repo_name: &str, records: &[VerbRecord]) {
    let Ok(path) = std::env::var("BASEMIND_HARDEN_VERBS_RESULTS") else {
        return;
    };
    let line = serde_json::json!({ "repo_name": repo_name, "verbs": records });
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{line}");
    }
}

fn print_table(records: &[VerbRecord]) {
    eprintln!(
        "[verbs] {:<34} {:>7} {:>10} {:>10}  tp/miss/fp",
        "case", "status", "p50 us", "p95 us"
    );
    for record in records {
        eprintln!(
            "[verbs] {:<34} {:>7?} {:>10} {:>10}  {}/{}/{}",
            record.label,
            record.status,
            record.p50_us,
            record.p95_us,
            record.true_positives,
            record.missed,
            record.spurious,
        );
    }
}

/// The verb pass over the checkout `BASEMIND_HARDEN_REPO` names (this repository), writing its record
/// to `BASEMIND_HARDEN_VERBS_RESULTS`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "verb precision and latency pass; invoke via scripts/harden.sh with BASEMIND_HARDEN_VERBS=1"]
async fn harden_verbs() {
    let repo = std::env::var("BASEMIND_HARDEN_REPO")
        .map(PathBuf::from)
        .expect("BASEMIND_HARDEN_REPO must point at the basemind checkout");
    assert!(
        repo.join("crates/basemind-engine").is_dir(),
        "the golden table is written for the basemind checkout; {} is not one",
        repo.display()
    );
    assert!(
        std::env::var_os(basemind::store::DATA_HOME_ENV).is_some() && std::env::var_os("BASEMIND_COMMS_DIR").is_some(),
        "set BASEMIND_DATA_HOME and BASEMIND_COMMS_DIR to a throwaway directory (scripts/harden.sh does)"
    );
    basemind::cli::env_config::install_from_env().expect("install the engine configuration");

    let scan_root = repo.clone();
    tokio::task::spawn_blocking(move || super::run_scan(&scan_root))
        .await
        .expect("scan join");

    // One session at a time: the CLI-only tools take the workspace's write lock, and a second
    // in-process session on the same checkout holds it, so those calls answered `busy` instead of
    // running (run 48953592614). The plain pass closes before the CLI pass opens.
    let table = cases::table(&repo);
    let (cli_cases, plain_cases): (Vec<&Case>, Vec<&Case>) =
        table.iter().partition(|case| super::CLI_TOOLS.contains(&case.tool));
    let mut records: Vec<VerbRecord> = Vec::with_capacity(table.len());
    let svc = super::connect(&repo).await;
    for case in &plain_cases {
        records.push(run_case(&svc, case).await);
    }
    let _ = svc.cancel().await;
    let cli = super::connect_cli(&repo).await;
    for case in &cli_cases {
        records.push(run_case(&cli, case).await);
    }
    let _ = cli.cancel().await;

    let fallbacks = flag_name_only_fallbacks(&mut records);
    print_table(&records);
    eprintln!("[verbs] name_only fallbacks where a pinned definition resolves the call: {fallbacks}");
    append_verbs("basemind", &records);

    let failures: Vec<String> = records
        .iter()
        .filter(|record| record.status == Status::Fail)
        .map(|record| format!("{}: {}", record.label, record.notes.join("; ")))
        .collect();
    assert!(
        failures.is_empty(),
        "{} verb case(s) answered wrongly:\n  - {}",
        failures.len(),
        failures.join("\n  - ")
    );
}

/// Whether `path` is under `dir`, a prefix ending in `/`.
pub fn under(path: &str, dir: &str) -> bool {
    path.starts_with(dir)
}

/// The lines of the file `rel` under `root`, as a text editor numbers them.
pub fn source_lines(root: &Path, rel: &str) -> Vec<String> {
    std::fs::read_to_string(root.join(rel))
        .unwrap_or_else(|error| panic!("read {rel}: {error}"))
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The 1-based number of the first line of `rel` holding `needle`.
pub fn line_of(root: &Path, rel: &str, needle: &str) -> u32 {
    source_lines(root, rel)
        .iter()
        .position(|line| line.contains(needle))
        .map(|at| at as u32 + 1)
        .unwrap_or_else(|| panic!("{rel} no longer holds `{needle}`; update tests/harden/verbs_cases.rs"))
}

/// A JSON number, or a numeric string (TOON writes both).
pub fn number(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

/// The rows of a `code_symbols` answer: `(path, line, text after the line)`.
pub fn symbol_rows(body: &Value) -> Vec<(String, u32, String)> {
    let rows = body
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    rows.iter()
        .filter_map(Value::as_str)
        .filter_map(|row| {
            let (path, rest) = row.split_once(':')?;
            let (line, text) = rest.split_once(": ")?;
            Some((path.to_string(), line.trim().parse().ok()?, text.to_string()))
        })
        .collect()
}

/// `path:line` of every match row of a `code_grep` answer (context rows, `<line>- text`, are left out).
pub fn grep_hits(body: &Value) -> BTreeSet<String> {
    fn rows(value: &Value, path: &str, out: &mut BTreeSet<String>) {
        match value {
            Value::String(row) => {
                let digits: String = row.chars().take_while(char::is_ascii_digit).collect();
                if !digits.is_empty() && row[digits.len()..].starts_with(':') {
                    out.insert(format!("{path}:{digits}"));
                }
            }
            Value::Array(items) => items.iter().for_each(|item| rows(item, path, out)),
            Value::Object(groups) => groups.values().for_each(|group| rows(group, path, out)),
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    if let Some(files) = body.get("hits").and_then(Value::as_object) {
        for (path, groups) in files {
            rows(groups, path, &mut out);
        }
    }
    out
}

/// One `code_refs` call site: `(path, line, resolution)`. A row without `resolution` has the page's
/// `resolution_default`, and a page without one is `name_only`.
pub fn ref_rows(body: &Value) -> Vec<(String, u64, String)> {
    let default = body
        .get("resolution_default")
        .and_then(Value::as_str)
        .unwrap_or("name_only");
    let mut out = Vec::new();
    if let Some(files) = body.get("hits").and_then(Value::as_object) {
        for (path, rows) in files {
            for row in rows.as_array().into_iter().flatten() {
                let line = row.get("line").and_then(number).unwrap_or(0);
                let resolution = row.get("resolution").and_then(Value::as_str).unwrap_or(default);
                out.push((path.clone(), line, resolution.to_string()));
            }
        }
    }
    out
}

/// The paths of a `find_files` answer, in order: each row is a path or an object holding one.
pub fn file_paths(body: &Value) -> Vec<String> {
    body.get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            row.as_str()
                .or_else(|| row.get("path").and_then(Value::as_str))
                .map(str::to_owned)
        })
        .collect()
}
