//! The per-worker memory and CPU budgets of the ty engine (#773), measured over a corpus named by
//! `BASEMIND_TY_BUDGET_CORPUS` (a directory of Python files; synthetic or public, never committed).
//! Unset, the corpus is `target/python-corpus/flask`, which `scripts/fetch_python_corpus.sh`
//! fetches at a pinned commit. The tests are `#[ignore]`d because they need that corpus and a quiet
//! machine:
//!
//! ```text
//! bash scripts/fetch_python_corpus.sh
//! cargo test --release -p basemind-engine --features code-intel-ty -- --ignored ty_budget
//! ```
//!
//! Set `BASEMIND_TY_BUDGET_CORPUS=/path/to/corpus` to measure another tree.
//!
//! The cross-engine budgets (peak RSS and wall time against the stack-graph rules, the `__text`
//! growth of the `full` binary) need one process per engine and are checked by
//! `scripts/measure_python_resolver.sh` and `scripts/check_ty_binary_size.sh`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use super::*;
use crate::intel::python_hybrid::MAX_RETAINED_BYTES_PER_WORKER;

/// RSS allowed on top of [`MAX_RETAINED_BYTES_PER_WORKER`] for typeshed and the allocator's slack.
const BASELINE_SLACK_BYTES: u64 = 96 * 1024 * 1024;

/// The resolve workers the shared-pool test runs, more than [`MAX_DATABASES`] so they contend.
const CONTENDING_WORKERS: usize = 8;

/// The most files the budget tests resolve.
const MAX_FILES: usize = 2_000;

/// The corpus `scripts/fetch_python_corpus.sh` fetches when `BASEMIND_TY_BUDGET_CORPUS` is unset.
fn default_corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/python-corpus/flask")
}

fn corpus() -> Option<PathBuf> {
    std::env::var_os("BASEMIND_TY_BUDGET_CORPUS")
        .map(PathBuf::from)
        .or_else(|| Some(default_corpus()).filter(|root| root.is_dir()))
}

fn python_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "py") {
                found.push(path);
            }
        }
    }
    found.sort();
    found.truncate(MAX_FILES);
    found
}

/// The resident set of this process in bytes, read through `ps` so it works on macOS and Linux.
fn rss_bytes() -> u64 {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .expect("ps prints the RSS in KiB")
        * 1024
}

#[test]
#[ignore = "needs the corpus (scripts/fetch_python_corpus.sh or BASEMIND_TY_BUDGET_CORPUS) and a quiet machine"]
fn ty_budget_worker_retention_stays_under_the_cap() {
    let root = corpus().expect("run scripts/fetch_python_corpus.sh or set BASEMIND_TY_BUDGET_CORPUS");
    let files = python_files(&root);
    assert!(!files.is_empty(), "no .py files under {}", root.display());
    let handle = std::thread::spawn(move || {
        let before = rss_bytes();
        let started = Instant::now();
        let mut peak_growth = 0u64;
        let mut resolved = 0usize;
        for path in &files {
            let Ok(source) = std::fs::read(path) else {
                continue;
            };
            let _ = TyNameEngine.resolve_names(&source);
            resolved += 1;
            if TyNameEngine.retained_bytes() > MAX_RETAINED_BYTES_PER_WORKER {
                TyNameEngine.trim();
            }
            peak_growth = peak_growth.max(rss_bytes().saturating_sub(before));
        }
        (resolved, peak_growth, started.elapsed())
    });
    let (resolved, growth, elapsed) = handle.join().expect("worker");
    eprintln!(
        "ty budget: {resolved} files, peak RSS growth {} MiB, {:?} ({:?}/file)",
        growth / (1024 * 1024),
        elapsed,
        elapsed / u32::try_from(resolved.max(1)).unwrap_or(u32::MAX)
    );
    assert!(
        growth <= MAX_RETAINED_BYTES_PER_WORKER + BASELINE_SLACK_BYTES,
        "a ty database grew by {growth} bytes over {resolved} files, over the {MAX_RETAINED_BYTES_PER_WORKER} cap plus slack; \
         lower RETAINED_BYTES_PER_SOURCE_BYTE or recycle the database sooner"
    );
}

#[test]
#[ignore = "needs the corpus (scripts/fetch_python_corpus.sh or BASEMIND_TY_BUDGET_CORPUS)"]
fn ty_budget_results_do_not_depend_on_the_files_resolved_before() {
    let root = corpus().expect("run scripts/fetch_python_corpus.sh or set BASEMIND_TY_BUDGET_CORPUS");
    let files = python_files(&root);
    let sources: Vec<Vec<u8>> = files
        .iter()
        .take(40)
        .filter_map(|path| std::fs::read(path).ok())
        .collect();
    let fresh: Vec<_> = sources
        .iter()
        .cloned()
        .map(|source| {
            std::thread::spawn(move || TyNameEngine.resolve_names(&source))
                .join()
                .expect("worker")
        })
        .collect();
    let reused = std::thread::spawn(move || {
        sources
            .iter()
            .map(|source| TyNameEngine.resolve_names(source))
            .collect::<Vec<_>>()
    })
    .join()
    .expect("worker");
    assert_eq!(fresh, reused, "a reused database must answer exactly as a fresh one");
}

#[test]
#[ignore = "needs the corpus (scripts/fetch_python_corpus.sh or BASEMIND_TY_BUDGET_CORPUS) and a quiet machine"]
fn ty_budget_many_workers_share_a_bounded_number_of_databases() {
    let root = corpus().expect("run scripts/fetch_python_corpus.sh or set BASEMIND_TY_BUDGET_CORPUS");
    let files = python_files(&root);
    assert!(!files.is_empty(), "no .py files under {}", root.display());
    let before = rss_bytes();
    let handles: Vec<_> = (0..CONTENDING_WORKERS)
        .map(|worker| {
            let files = files.clone();
            std::thread::spawn(move || {
                let mut peak_live = 0usize;
                for path in files.iter().skip(worker).step_by(CONTENDING_WORKERS) {
                    if let Ok(source) = std::fs::read(path) {
                        let _ = TyNameEngine.resolve_names(&source);
                    }
                    peak_live = peak_live.max(lock_pool().live);
                }
                peak_live
            })
        })
        .collect();
    let peak_live = handles
        .into_iter()
        .map(|handle| handle.join().expect("worker"))
        .max()
        .unwrap_or(0);
    let growth = rss_bytes().saturating_sub(before);
    eprintln!(
        "ty budget: {CONTENDING_WORKERS} workers, {peak_live} databases, RSS growth {} MiB",
        growth / (1024 * 1024)
    );
    assert!(
        peak_live <= MAX_DATABASES,
        "{CONTENDING_WORKERS} workers kept {peak_live} ty databases alive, over the cap of {MAX_DATABASES}"
    );
    assert!(
        growth <= MAX_DATABASES as u64 * (MAX_RETAINED_BYTES_PER_WORKER + BASELINE_SLACK_BYTES),
        "the shared ty databases grew by {growth} bytes, over {MAX_DATABASES} caps plus slack"
    );
}
