//! Robustness sweep of the stack-graph rulesets over real corpora (#837).
//!
//! `tsg_sweep_<lang>` walks a checkout of public code, calls `resolve_stackgraph_detailed` on
//! every file of the language and buckets the outcome per `DegradedReason`. The tests are
//! `#[ignore]`d and read the checkout from `BASEMIND_TSG_CORPUS_<LANG>` (upper case, for example
//! `BASEMIND_TSG_CORPUS_JAVA`); without it they print a skip message and pass.
//!
//! ```text
//! BASEMIND_TSG_CORPUS_JAVA=/path/to/checkout \
//!   cargo test --features code-intel-stack --test tsg_sweep tsg_sweep_java -- --ignored --nocapture
//! ```
#![cfg(feature = "code-intel-stack")]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use basemind::intel::model::DegradedReason;
use basemind::intel::stackgraph::resolve_stackgraph_detailed;

/// Most failing paths printed per bucket.
const MAX_LISTED_FAILURES: usize = 25;

/// Ceiling, in percent of the files swept, on the share that degrade. Permissive until each
/// language has a measured baseline; ratchet a value down to the measured rate plus a small
/// margin once its first sweep has run.
const CEILING_JAVA: f64 = 100.0;
const CEILING_CSHARP: f64 = 100.0;
const CEILING_GO: f64 = 100.0;
const CEILING_BASH: f64 = 100.0;
const CEILING_STARLARK: f64 = 100.0;
const CEILING_HCL: f64 = 100.0;
const CEILING_TERRAFORM: f64 = 100.0;
const CEILING_PROTO: f64 = 100.0;
const CEILING_PYTHON: f64 = 100.0;

/// Files larger than this are not read: the engine gives up on them anyway (`node_cap`) and the
/// sweep would only spend time loading them.
const MAX_SWEEP_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// What one sweep found.
#[derive(Debug, Default)]
struct SweepReport {
    ok: usize,
    skipped_large: usize,
    resolved_refs: usize,
    unbound_refs: usize,
    degraded: BTreeMap<&'static str, Vec<PathBuf>>,
}

impl SweepReport {
    fn total(&self) -> usize {
        self.ok + self.degraded_count()
    }

    fn degraded_count(&self) -> usize {
        self.degraded.values().map(Vec::len).sum()
    }

    fn degraded_percent(&self) -> f64 {
        match self.total() {
            0 => 0.0,
            total => self.degraded_count() as f64 * 100.0 / total as f64,
        }
    }

    fn print(&self, lang: &str) {
        println!(
            "tsg sweep {lang}: {} files, {} ok, {} degraded ({:.2}%)",
            self.total(),
            self.ok,
            self.degraded_count(),
            self.degraded_percent()
        );
        println!("{:<14}{:>8}", "bucket", "files");
        println!("{:<14}{:>8}", "ok", self.ok);
        println!("{:<14}{:>8}", "skipped>2MiB", self.skipped_large);
        let refs = self.resolved_refs + self.unbound_refs;
        if refs > 0 {
            println!(
                "references: {refs} total, {} resolved in-file ({:.2}%)",
                self.resolved_refs,
                self.resolved_refs as f64 * 100.0 / refs as f64
            );
        }
        for (reason, paths) in &self.degraded {
            println!("{reason:<14}{:>8}", paths.len());
        }
        for (reason, paths) in &self.degraded {
            for path in paths.iter().take(MAX_LISTED_FAILURES) {
                println!("  {reason}: {}", path.display());
            }
            if paths.len() > MAX_LISTED_FAILURES {
                println!("  {reason}: ... {} more", paths.len() - MAX_LISTED_FAILURES);
            }
        }
    }
}

/// Every file under `root` whose extension is in `extensions` or whose file name is in `names`,
/// skipping hidden directories, in a stable order.
fn collect_files(root: &Path, extensions: &[&str], names: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !entry.file_name().to_string_lossy().starts_with('.') {
                    pending.push(path);
                }
            } else if kind.is_file() {
                let by_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| names.contains(&n));
                let by_ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| extensions.contains(&e));
                if by_name || by_ext {
                    found.push(path);
                }
            }
        }
    }
    found.sort();
    found
}

/// Resolve every matching file under `root` and bucket the outcomes.
fn sweep(lang: &'static str, root: &Path, extensions: &[&str], names: &[&str]) -> SweepReport {
    let mut report = SweepReport::default();
    for path in collect_files(root, extensions, names) {
        if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_SWEEP_FILE_BYTES) {
            report.skipped_large += 1;
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        match resolve_stackgraph_detailed(lang, &bytes) {
            Ok(refs) => {
                report.ok += 1;
                report.resolved_refs += refs.intra.len();
                report.unbound_refs += refs.unbound.len();
            }
            Err(reason) => report.degraded.entry(reason_name(reason)).or_default().push(path),
        }
    }
    report
}

fn reason_name(reason: DegradedReason) -> &'static str {
    reason.as_str()
}

/// Run the sweep for `lang` when its corpus variable is set, print the table and assert the
/// ceiling.
fn run_sweep(lang: &'static str, env_suffix: &str, extensions: &[&str], names: &[&str], ceiling: f64) {
    let var = format!("BASEMIND_TSG_CORPUS_{env_suffix}");
    let Some(root) = std::env::var_os(&var).map(PathBuf::from) else {
        println!("skipping tsg_sweep_{lang}: {var} is not set");
        return;
    };
    assert!(root.is_dir(), "{var} must name a directory: {}", root.display());
    let report = sweep(lang, &root, extensions, names);
    report.print(lang);
    assert!(report.total() > 0, "{var}={} holds no {lang} files", root.display());
    assert!(
        report.degraded_percent() <= ceiling,
        "{lang}: {:.2}% of {} files degraded, above the {ceiling}% ceiling",
        report.degraded_percent(),
        report.total()
    );
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_JAVA"]
fn tsg_sweep_java() {
    run_sweep("java", "JAVA", &["java"], &[], CEILING_JAVA);
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_CSHARP"]
fn tsg_sweep_csharp() {
    run_sweep("csharp", "CSHARP", &["cs"], &[], CEILING_CSHARP);
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_GO"]
fn tsg_sweep_go() {
    run_sweep("go", "GO", &["go"], &[], CEILING_GO);
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_BASH"]
fn tsg_sweep_bash() {
    run_sweep("bash", "BASH", &["sh", "bash"], &[], CEILING_BASH);
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_STARLARK"]
fn tsg_sweep_starlark() {
    run_sweep(
        "starlark",
        "STARLARK",
        &["bzl", "star", "bazel"],
        &["BUILD", "WORKSPACE"],
        CEILING_STARLARK,
    );
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_HCL"]
fn tsg_sweep_hcl() {
    run_sweep("hcl", "HCL", &["hcl"], &[], CEILING_HCL);
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_TERRAFORM"]
fn tsg_sweep_terraform() {
    run_sweep("terraform", "TERRAFORM", &["tf"], &[], CEILING_TERRAFORM);
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_PROTO"]
fn tsg_sweep_proto() {
    run_sweep("proto", "PROTO", &["proto"], &[], CEILING_PROTO);
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_PYTHON"]
fn tsg_sweep_python() {
    run_sweep("python", "PYTHON", &["py"], &[], CEILING_PYTHON);
}

/// The harness itself: a valid file, one over the size cap and one that is not UTF-8 land in the
/// expected buckets, and a file of another language is not swept.
#[test]
fn sweep_harness_buckets_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ok.go"), "package main\n\nfunc main() {}\n").unwrap();
    let oversized = format!("package big\n// {}\n", "x".repeat(600 * 1024));
    fs::write(dir.path().join("big.go"), oversized).unwrap();
    fs::write(dir.path().join("bad.go"), [0xff_u8, 0xfe, 0xfd]).unwrap();
    fs::write(dir.path().join("note.txt"), "not go").unwrap();

    let report = sweep("go", dir.path(), &["go"], &[]);

    assert_eq!(report.total(), 3);
    assert_eq!(report.ok, 1);
    assert_eq!(report.degraded.get("node_cap").map(Vec::len), Some(1));
    assert_eq!(report.degraded.get("non_utf8").map(Vec::len), Some(1));
    assert!((report.degraded_percent() - 200.0 / 3.0).abs() < 1e-9);
}
