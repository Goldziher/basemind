//! Robustness sweep of the stack-graph rulesets over real corpora (#837).
//!
//! `tsg_sweep_<lang>` walks a checkout of public code, calls `resolve_stackgraph_diagnosed` on
//! every file of the language and buckets the outcome per `DegradedReason`, then groups the
//! failures by cause (the engine's failure detail with digits folded away). The tests are
//! `#[ignore]`d and read the checkout from `BASEMIND_TSG_CORPUS_<LANG>` (upper case, for example
//! `BASEMIND_TSG_CORPUS_JAVA`); without it they print a skip message and pass. The failure ceiling
//! of a language is its `CEILING_<LANG>` constant, which `BASEMIND_TSG_CEILING_<LANG>` (a percent)
//! overrides for one run. `scripts/tsg_sweep_corpora.sh` clones the public corpora and prints the
//! exact commands.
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
use basemind::intel::stackgraph::{CauseCounts, FailureCause, resolve_stackgraph_diagnosed};

/// Most failing paths printed per bucket.
const MAX_LISTED_FAILURES: usize = 25;

/// Ceiling, in percent of the files swept, on the share that degrade. Permissive until each
/// language has a measured baseline; ratchet a value down to the measured rate plus a small
/// margin once its first sweep has run. Measured: Java 1.11% (gson, 3 of 271 files, all `node_cap`)
/// and C# 3.79% (Newtonsoft.Json, 36 of 951) before the conditional-compilation retry.
const CEILING_JAVA: f64 = 1.5;
const CEILING_CSHARP: f64 = 1.5;
const CEILING_GO: f64 = 1.0;
const CEILING_BASH: f64 = 20.0;
const CEILING_STARLARK: f64 = 1.0;
const CEILING_HCL: f64 = 1.0;
const CEILING_TERRAFORM: f64 = 1.0;
const CEILING_PROTO: f64 = 1.0;
const CEILING_PYTHON: f64 = 3.0;

/// The ceiling of a language run: `BASEMIND_TSG_CEILING_<suffix>` when it parses as a percent,
/// else the language's `CEILING_*` constant.
fn ceiling_for(env_suffix: &str, default: f64) -> f64 {
    let var = format!("BASEMIND_TSG_CEILING_{env_suffix}");
    parse_ceiling(std::env::var(&var).ok().as_deref(), &var, default)
}

/// `value` as a percent in `0..=100`; an unset value is `default` and a malformed one panics, so a
/// typo never silently restores the permissive ceiling.
fn parse_ceiling(value: Option<&str>, var: &str, default: f64) -> f64 {
    let Some(raw) = value else { return default };
    match raw.trim().parse::<f64>() {
        Ok(percent) if (0.0..=100.0).contains(&percent) => percent,
        _ => panic!("{var} must be a percent between 0 and 100, got {raw:?}"),
    }
}

/// Files larger than this are not read: the engine gives up on them anyway (`node_cap`) and the
/// sweep would only spend time loading them.
const MAX_SWEEP_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// The pinned HCL and Terraform corpus is a Terraform module, whose files are `.tf` and `.tfvars`;
/// `.hcl` alone matched none of them.
const HCL_EXTENSIONS: &[&str] = &["hcl", "tf", "tfvars"];

/// What one sweep found.
#[derive(Debug, Default)]
struct SweepReport {
    ok: usize,
    skipped_large: usize,
    resolved_refs: usize,
    unbound_refs: usize,
    degraded: BTreeMap<&'static str, Vec<PathBuf>>,
    /// Failure counts per specific cause (too large, step cap, deadline, syntax error, ...).
    cause_counts: CauseCounts,
    /// The files behind each specific cause, for the offending-path listing.
    cause_paths: BTreeMap<FailureCause, Vec<PathBuf>>,
    /// Failing files grouped by reason and normalised detail; see [`cause_signature`].
    causes: BTreeMap<(&'static str, String), Vec<PathBuf>>,
}

/// Longest cause signature kept; the detail past it is per-file noise.
const MAX_SIGNATURE_CHARS: usize = 120;

/// The first line of a failure detail with every run of digits folded to `N` and cut to
/// [`MAX_SIGNATURE_CHARS`], so failures that differ only in counters, lines or byte sizes share a
/// cause.
fn cause_signature(detail: &str) -> String {
    let mut out = String::new();
    let mut in_digits = false;
    for c in detail.lines().next().unwrap_or("").chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('N');
            }
            in_digits = true;
        } else {
            in_digits = false;
            out.push(c);
        }
    }
    out.chars().take(MAX_SIGNATURE_CHARS).collect()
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

    /// Failure causes, most frequent first, each with its first example path.
    fn print_causes(&self) {
        if self.causes.is_empty() {
            return;
        }
        let mut ranked: Vec<_> = self.causes.iter().collect();
        ranked.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));
        println!("failure causes:");
        for ((reason, signature), paths) in ranked {
            println!("{:>8}  {reason}: {signature}", paths.len());
            if let Some(first) = paths.first() {
                println!("          e.g. {}", first.display());
            }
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
        println!("{lang} failures by cause: {}", self.cause_counts.summary());
        self.print_causes();
        for (cause, paths) in &self.cause_paths {
            let name = cause.as_str();
            for path in paths.iter().take(MAX_LISTED_FAILURES) {
                println!("  {name}: {}", path.display());
            }
            if paths.len() > MAX_LISTED_FAILURES {
                println!("  {name}: ... {} more", paths.len() - MAX_LISTED_FAILURES);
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
        match resolve_stackgraph_diagnosed(lang, &bytes) {
            Ok(refs) => {
                report.ok += 1;
                report.resolved_refs += refs.intra.len();
                report.unbound_refs += refs.unbound.len();
            }
            Err(failure) => {
                let reason = reason_name(failure.reason);
                report.cause_counts.record(failure.cause);
                report.cause_paths.entry(failure.cause).or_default().push(path.clone());
                report
                    .causes
                    .entry((reason, cause_signature(&failure.detail)))
                    .or_default()
                    .push(path.clone());
                report.degraded.entry(reason).or_default().push(path);
            }
        }
    }
    report
}

fn reason_name(reason: DegradedReason) -> &'static str {
    reason.as_str()
}

/// Run the sweep for `lang` when its corpus variable is set, print the table and assert the
/// ceiling.
fn run_sweep(lang: &'static str, env_suffix: &str, extensions: &[&str], names: &[&str], default_ceiling: f64) {
    let var = format!("BASEMIND_TSG_CORPUS_{env_suffix}");
    let Some(root) = std::env::var_os(&var).map(PathBuf::from) else {
        println!("skipping tsg_sweep_{lang}: {var} is not set");
        return;
    };
    assert!(root.is_dir(), "{var} must name a directory: {}", root.display());
    let ceiling = ceiling_for(env_suffix, default_ceiling);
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
    run_sweep("hcl", "HCL", HCL_EXTENSIONS, &[], CEILING_HCL);
}

#[test]
#[ignore = "needs BASEMIND_TSG_CORPUS_TERRAFORM"]
fn tsg_sweep_terraform() {
    run_sweep("terraform", "TERRAFORM", HCL_EXTENSIONS, &[], CEILING_TERRAFORM);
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
    assert_eq!(report.cause_counts.count(FailureCause::TooLarge), 1);
    assert_eq!(report.cause_counts.count(FailureCause::NonUtf8), 1);
    assert_eq!(report.cause_counts.summary(), "too_large=1 non_utf8=1");
    assert_eq!(report.cause_paths[&FailureCause::TooLarge].len(), 1);
    assert!((report.degraded_percent() - 200.0 / 3.0).abs() < 1e-9);
}

/// Failures group by reason and detail: counters and sizes fold away, and the first line only is
/// kept.
#[test]
fn cause_signature_folds_digits_and_keeps_the_first_line() {
    assert_eq!(
        cause_signature("steps=600001 phases=3 paths=17\nsecond"),
        "steps=N phases=N paths=N"
    );
    assert_eq!(cause_signature(""), "");
    assert_eq!(cause_signature(&"a".repeat(500)).chars().count(), MAX_SIGNATURE_CHARS);
}

/// A file the engine gives up on is reported with its cause, and the file counts under its reason.
#[test]
fn sweep_groups_failures_by_cause() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.go"), [0xff_u8, 0xfe]).unwrap();
    fs::write(dir.path().join("b.go"), [0xfd_u8, 0xfc]).unwrap();
    fs::write(dir.path().join("ok.go"), "package main\n").unwrap();

    let report = sweep("go", dir.path(), &["go"], &[]);

    assert_eq!(report.causes.len(), 1);
    let (key, paths) = report.causes.iter().next().unwrap();
    assert_eq!(key.0, "non_utf8");
    assert!(key.1.starts_with("source is not UTF-N"), "{}", key.1);
    assert_eq!(paths.len(), 2);
}

/// The extension list the HCL and Terraform sweeps share finds `.tf` and `.tfvars` files.
#[test]
fn hcl_sweep_sees_terraform_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("main.tf"), "variable \"a\" {}\n").unwrap();
    fs::write(dir.path().join("prod.tfvars"), "a = 1\n").unwrap();
    fs::write(dir.path().join("note.txt"), "x").unwrap();

    assert_eq!(collect_files(dir.path(), HCL_EXTENSIONS, &[]).len(), 2);
}

/// An unset ceiling is the constant, a set one is the percent, and a malformed or out-of-range one
/// is refused.
#[test]
fn ceiling_override_parses_a_percent_and_refuses_garbage() {
    assert!((parse_ceiling(None, "V", 7.5) - 7.5).abs() < f64::EPSILON);
    assert!((parse_ceiling(Some(" 2.5 "), "V", 7.5) - 2.5).abs() < f64::EPSILON);
    for bad in ["abc", "-1", "100.1", ""] {
        let refused = std::panic::catch_unwind(|| parse_ceiling(Some(bad), "V", 7.5));
        assert!(refused.is_err(), "{bad:?} must be refused");
    }
}
