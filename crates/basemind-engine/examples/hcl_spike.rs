//! Spike #827 driver: resolve the Terraform files of a corpus with `hcl-edit`, or with the current
//! stack-graph ruleset as the baseline, and print `key=value` totals plus a sample of edges.
//!
//! ```text
//! hcl_spike --engine spike|tsg CORPUS_DIR [--sample N]
//! ```
//!
//! Run through `scripts/hardening/measure_hcl_spike.sh`, which adds peak memory and the comparison.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use basemind_engine::intel::hcl_spike::{EdgeScope, SourceFile, SpikeOutput, resolve};
use basemind_engine::intel::stackgraph::resolve_stackgraph_detailed;

/// Files larger than this are skipped, as the stack-graph sweep does.
const MAX_FILE_BYTES: u64 = 2 << 20;
const SKIPPED_DIRS: [&str; 3] = [".git", ".terraform", "node_modules"];

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() && !SKIPPED_DIRS.contains(&name.as_str()) {
            collect(&path, out);
        } else if kind.is_file() && name.ends_with(".tf") && entry.metadata().is_ok_and(|m| m.len() <= MAX_FILE_BYTES) {
            out.push(path);
        }
    }
}

fn line_of(text: &str, byte: u32) -> (usize, &str) {
    let byte = (byte as usize).min(text.len());
    let line = text[..byte].matches('\n').count() + 1;
    let start = text[..byte].rfind('\n').map_or(0, |at| at + 1);
    let end = text[byte..].find('\n').map_or(text.len(), |at| byte + at);
    (line, text[start..end].trim())
}

fn run_spike(files: &[SourceFile], sample: usize) {
    let started = Instant::now();
    let out: SpikeOutput = resolve(files);
    let elapsed = started.elapsed();
    let count = |scope: EdgeScope| out.edges.iter().filter(|edge| edge.scope == scope).count();
    println!("engine=spike");
    println!("files={}", files.len());
    println!("parse_failures={}", out.parse_failures.len());
    println!("edges={}", out.edges.len());
    println!("edges_same_file={}", count(EdgeScope::SameFile));
    println!("edges_same_module={}", count(EdgeScope::SameModule));
    println!("edges_child_module={}", count(EdgeScope::ChildModule));
    println!("unbound={}", out.unbound.len());
    println!("elapsed_ms={}", elapsed.as_millis());
    for (path, message) in out.parse_failures.iter().take(10) {
        println!("parse_failure_sample={path}: {}", message.lines().next().unwrap_or(""));
    }
    let text = |path: &str| {
        files
            .iter()
            .find(|file| file.path == path)
            .map_or("", |file| file.text.as_str())
    };
    let stride = (out.edges.len() / sample.max(1)).max(1);
    for (index, edge) in out.edges.iter().step_by(stride).take(sample).enumerate() {
        let (use_line, use_text) = line_of(text(&edge.use_file), edge.use_start);
        let (def_line, def_text) = line_of(text(&edge.def_file), edge.def_start);
        println!(
            "sample[{index}] {:?} {} | {}:{use_line}: {use_text} | -> {}:{def_line}: {def_text}",
            edge.scope, edge.address, edge.use_file, edge.def_file
        );
    }
}

fn run_tsg(files: &[SourceFile]) {
    let started = Instant::now();
    let (mut ok, mut degraded, mut intra, mut unbound) = (0usize, 0usize, 0usize, 0usize);
    for file in files {
        match resolve_stackgraph_detailed("terraform", file.text.as_bytes()) {
            Ok(refs) => {
                ok += 1;
                intra += refs.intra.len();
                unbound += refs.unbound.len();
            }
            Err(_) => degraded += 1,
        }
    }
    println!("engine=tsg");
    println!("files={}", files.len());
    println!("degraded={degraded}");
    println!("ok={ok}");
    println!("edges={intra}");
    println!("edges_same_file={intra}");
    println!("unbound={unbound}");
    println!("elapsed_ms={}", started.elapsed().as_millis());
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| args.iter().position(|arg| arg == flag).and_then(|at| args.get(at + 1));
    let engine = value("--engine").map_or("spike", String::as_str);
    let sample: usize = value("--sample").and_then(|n| n.parse().ok()).unwrap_or(0);
    let Some(root) = args
        .iter()
        .rfind(|arg| !arg.starts_with("--") && Path::new(arg).is_dir())
    else {
        eprintln!("usage: hcl_spike --engine spike|tsg CORPUS_DIR [--sample N]");
        std::process::exit(2);
    };
    let root = Path::new(root);
    let mut paths = Vec::new();
    collect(root, &mut paths);
    let files: Vec<SourceFile> = paths
        .iter()
        .filter_map(|path| {
            let text = fs::read_to_string(path).ok()?;
            let relative = path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
            Some(SourceFile { path: relative, text })
        })
        .collect();
    match engine {
        "spike" => run_spike(&files, sample),
        "tsg" => run_tsg(&files),
        other => {
            eprintln!("unknown engine {other:?}");
            std::process::exit(2);
        }
    }
}
