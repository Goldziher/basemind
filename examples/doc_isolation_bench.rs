//! Throughput of document extraction in thread mode against process mode (issue #567).
//!
//! ```text
//! doc_isolation_bench <corpus-dir> <basemind-binary> [workers] [rounds]
//! ```
//!
//! Extracts every supported document under `<corpus-dir>` with `workers` concurrent callers (default
//! 4, which is also the pool size of process mode), once to warm up and `rounds` times (default 5)
//! measured, in each mode, and prints one line per mode with documents per second. `<basemind-binary>`
//! is the release `basemind` the workers run as. Embedding is off in both modes, so the figures
//! compare parsing and chunking, which is what a worker does.
#![cfg(feature = "documents")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use basemind::config::engine::DocIsolation;
use basemind::extract::doc::{DocConfig, extract_doc};

const MIME_TYPES: &[(&str, &str)] = &[
    ("md", "text/markdown"),
    ("txt", "text/plain"),
    ("html", "text/html"),
    ("csv", "text/csv"),
    ("json", "application/json"),
    ("pdf", "application/pdf"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
];

fn collect(dir: &Path, out: &mut Vec<(PathBuf, &'static str)>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            collect(&path, out);
            continue;
        }
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if let Some((_, mime)) = MIME_TYPES.iter().find(|(known, _)| *known == extension) {
            out.push((path, mime));
        }
    }
}

/// Extract every file once, spread over `callers` threads; returns the elapsed seconds.
fn pass(files: &[(PathBuf, &'static str)], callers: usize, isolation: DocIsolation) -> f64 {
    let config = DocConfig {
        embed: false,
        embedding_preset: None,
        isolation,
        ..DocConfig::default()
    };
    let next = AtomicUsize::new(0);
    let started = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..callers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some((path, mime)) = files.get(index) else {
                        break;
                    };
                    if let Err(error) = extract_doc(path, Some(mime), &config) {
                        eprintln!("{}: {error}", path.display());
                    }
                }
            });
        }
    });
    started.elapsed().as_secs_f64()
}

fn measure(files: &[(PathBuf, &'static str)], callers: usize, rounds: usize, isolation: DocIsolation, label: &str) {
    pass(files, callers, isolation);
    let seconds: f64 = (0..rounds).map(|_| pass(files, callers, isolation)).sum();
    let documents = files.len() * rounds;
    println!(
        "mode={label} workers={callers} documents={documents} seconds={seconds:.3} docs_per_sec={:.2}",
        documents as f64 / seconds
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, corpus, program, rest @ ..] = args.as_slice() else {
        eprintln!("usage: doc_isolation_bench <corpus-dir> <basemind-binary> [workers] [rounds]");
        std::process::exit(2);
    };
    let workers: usize = rest.first().map_or(4, |v| v.parse().expect("workers"));
    let rounds: usize = rest.get(1).map_or(5, |v| v.parse().expect("rounds"));

    let mut files = Vec::new();
    collect(Path::new(corpus), &mut files);
    files.sort();
    assert!(!files.is_empty(), "no supported documents under {corpus}");

    basemind::store::init_isolated_cache();
    basemind::config::engine::update(|engine| {
        engine.doc_isolation.workers = workers;
        engine.doc_isolation.program = Some(program.into());
    });

    measure(&files, workers, rounds, DocIsolation::Thread, "thread");
    measure(&files, workers, rounds, DocIsolation::Process, "process");
}
