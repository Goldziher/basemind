//! Measure the `resolver-rust` helper on one repository: the resident set during the initial
//! indexing (the workspace load the first lookup triggers) apart from the resident set the helper
//! keeps once it has answered, and the time of each.
//!
//! ```text
//! measure-resolver-rust <binary> <repo> [lookups] [memory-mb]
//! ```
//!
//! The helper is driven over the real framed transport, exactly as the host does: `Configure`
//! (with the deep mode on and a generous load budget), `Index` with the repository's tracked files,
//! then `ResolveModule` batches built from the `use` paths the repository spells. A thread samples
//! the child's resident set through `ps` every 100 ms while a call is in flight. The output is
//! `key<TAB>value` lines, read by `scripts/hardening/measure_ra_deep.sh`. Needs a binary built with
//! `--features code-intel-rust-analyzer`; without it every lookup misses and the numbers say so.

use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use basemind_component_conformance::{CaseError, Identity, Launcher, Session};
use basemind_component_protocol::{Configure, ModuleBatch, ModuleIndex, ModuleItem, Request, Response};

/// Lookups sent when the caller names no count.
const DEFAULT_LOOKUPS: usize = 200;

/// How often the sampler reads the child's resident set.
const SAMPLE_EVERY: Duration = Duration::from_millis(100);

/// How long the helper rests before its resident set is read as "after the first query".
const SETTLE: Duration = Duration::from_secs(3);

/// The longest the helper may take to answer one call, load included.
const CALL_DEADLINE: Duration = Duration::from_secs(1800);

const ENGINE: &str = "rust-analyzer";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (Some(binary), Some(repo)) = (arguments.first(), arguments.get(1)) else {
        eprintln!("usage: measure-resolver-rust <binary> <repo> [lookups] [memory-mb]");
        return ExitCode::from(2);
    };
    let lookups = arguments
        .get(2)
        .and_then(|count| count.parse().ok())
        .unwrap_or(DEFAULT_LOOKUPS);
    let memory_mb = arguments.get(3).and_then(|mb| mb.parse().ok());
    match measure(Path::new(binary), Path::new(repo), lookups, memory_mb) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("measure-resolver-rust: {error}");
            ExitCode::FAILURE
        }
    }
}

fn measure(binary: &Path, repo: &Path, lookups: usize, memory_mb: Option<u64>) -> Result<(), CaseError> {
    let repo =
        std::fs::canonicalize(repo).map_err(|error| CaseError::failed(format!("{}: {error}", repo.display())))?;
    let files = tracked_files(&repo)?;
    let rust_files: Vec<&String> = files.iter().filter(|file| file.ends_with(".rs")).collect();
    let items = use_lookups(&repo, &rust_files, lookups);
    if items.is_empty() {
        return Err(CaseError::failed(
            "the repository spells no plain `use` path to look up",
        ));
    }
    let binary =
        std::fs::canonicalize(binary).map_err(|error| CaseError::failed(format!("{}: {error}", binary.display())))?;
    let launcher = Launcher::new(binary, Identity::new("resolver-rust", "0.0.0")).deadline(CALL_DEADLINE);
    let mut session = launcher.start()?;
    session.handshake()?;
    let pid = session.pid();
    let spawned_kib = rss_kib(pid).unwrap_or(0);

    let configure = Request::Configure(Configure {
        config_id: 1,
        fingerprint: String::new(),
        toml: configuration(&repo, memory_mb),
    });
    expect(session.call(1, &configure)?, "Configured")?;
    expect(
        session.call(2, &Request::Index(ModuleIndex { files: files.clone() }))?,
        "Indexed",
    )?;

    // The first lookup loads the Cargo workspace: its peak is the initial-indexing cost.
    let (first, loading) = sampled(pid, || ask(&mut session, 3, &items[..1]))?;
    let first_hit = first.first().is_some_and(Option::is_some);
    std::thread::sleep(SETTLE);
    let resident_kib = rss_kib(pid).unwrap_or(0);

    // The rest of the batch is answered by the resident host.
    let (rest, resident_run) = sampled(pid, || ask(&mut session, 4, &items[1..]))?;
    let hits = usize::from(first_hit) + rest.iter().filter(|target| target.is_some()).count();

    let rows = [
        ("rust_files", rust_files.len().to_string()),
        ("lookups", items.len().to_string()),
        ("lookup_hits", hits.to_string()),
        ("spawned_rss_mb", mb(spawned_kib).to_string()),
        ("initial_index_peak_rss_mb", mb(loading.peak_kib).to_string()),
        ("initial_index_seconds", format!("{:.1}", loading.seconds)),
        ("resident_rss_mb", mb(resident_kib).to_string()),
        ("resident_peak_rss_mb", mb(resident_run.peak_kib).to_string()),
        ("resident_batch_seconds", format!("{:.2}", resident_run.seconds)),
    ];
    for (key, value) in rows {
        println!("{key}\t{value}");
    }
    Ok(())
}

/// One timed call and the peak resident set the sampler saw while it ran.
struct Run {
    peak_kib: u64,
    seconds: f64,
}

/// Run `call` while a thread samples the resident set of `pid`.
fn sampled<T>(pid: u32, call: impl FnOnce() -> Result<T, CaseError>) -> Result<(T, Run), CaseError> {
    let peak = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let sampler = {
        let (peak, done) = (Arc::clone(&peak), Arc::clone(&done));
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if let Some(kib) = rss_kib(pid) {
                    peak.fetch_max(kib, Ordering::Relaxed);
                }
                std::thread::sleep(SAMPLE_EVERY);
            }
        })
    };
    let started = Instant::now();
    let result = call();
    let seconds = started.elapsed().as_secs_f64();
    done.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    let value = result?;
    Ok((
        value,
        Run {
            peak_kib: peak.load(Ordering::Relaxed),
            seconds,
        },
    ))
}

fn ask(session: &mut Session, id: u64, items: &[ModuleItem]) -> Result<Vec<Option<String>>, CaseError> {
    let batch = Request::ResolveModule(ModuleBatch {
        config_id: 1,
        engine: ENGINE.to_owned(),
        lookups: items.to_vec(),
    });
    match session.call(id, &batch)? {
        Response::Modules(result) => Ok(result.targets),
        other => Err(CaseError::failed(format!("a module answer, got {other:?}"))),
    }
}

fn expect(response: Response, name: &str) -> Result<(), CaseError> {
    let matches = matches!(
        (&response, name),
        (Response::Configured, "Configured") | (Response::Indexed, "Indexed")
    );
    if matches {
        Ok(())
    } else {
        Err(CaseError::failed(format!("expected {name}, got {response:?}")))
    }
}

/// The `Configure` payload: the deep mode on with budgets generous enough for a large workspace.
fn configuration(repo: &Path, memory_mb: Option<u64>) -> String {
    let root = toml_string(&repo.to_string_lossy());
    let mut toml = format!(
        "root = {root}\n[code_intel.rust_analyzer]\nenabled = true\nmax_files = 1000000\nload_timeout_secs = 1500\n\
         batch_timeout_secs = 1500\n"
    );
    if let Some(memory_mb) = memory_mb {
        toml.push_str(&format!("[components.limits]\nmemory_mb = {memory_mb}\n"));
    }
    toml
}

/// `value` as a TOML basic string.
fn toml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The files git tracks under `repo`, repository-relative with forward slashes.
fn tracked_files(repo: &Path) -> Result<Vec<String>, CaseError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-files", "-z"])
        .output()
        .map_err(|error| CaseError::failed(format!("git ls-files: {error}")))?;
    if !output.status.success() {
        return Err(CaseError::failed(format!("git ls-files failed in {}", repo.display())));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|file| !file.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Up to `limit` lookups, one per plain `use a::b::c;` line, spread over the Rust files.
fn use_lookups(repo: &Path, files: &[&String], limit: usize) -> Vec<ModuleItem> {
    let mut items = Vec::new();
    'files: for file in files {
        let Ok(source) = std::fs::read_to_string(repo.join(file)) else {
            continue;
        };
        for line in source.lines() {
            if let Some(path) = plain_use(line) {
                items.push(ModuleItem {
                    importer: (*file).clone(),
                    specifier: path.to_owned(),
                    imported: None,
                    submodule: false,
                    package: None,
                });
                if items.len() >= limit {
                    break 'files;
                }
                // One use per file keeps the sample spread over the repository.
                continue 'files;
            }
        }
    }
    items
}

/// The path of a line that is exactly `use a::b::c;`, with an optional `pub` before it.
fn plain_use(line: &str) -> Option<&str> {
    let line = line.trim();
    let line = line.strip_prefix("pub ").unwrap_or(line);
    let path = line.strip_prefix("use ")?.strip_suffix(';')?;
    (path.contains("::") && path.chars().all(|ch| ch == '_' || ch == ':' || ch.is_alphanumeric())).then_some(path)
}

/// The resident set of `pid` in KiB, through `ps`.
fn rss_kib(pid: u32) -> Option<u64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn mb(kib: u64) -> u64 {
    kib / 1024
}
