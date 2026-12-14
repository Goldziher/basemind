//! The disagreement dump between the Python resolver engines (#772, #774): run one engine over a
//! tree, then compare two runs. `scripts/measure_python_resolver.sh` drives both steps.
//!
//! ```text
//! python_resolver_dump run --engine stackgraph|hybrid|ty --root DIR --out FILE.tsv
//! python_resolver_dump compare --root DIR --a A.tsv --b B.tsv --a-name N --b-name N --out DIR
//!                              [--sample N --seed S]
//! ```
//!
//! `run` resolves every `.py` file under `--root` with the chosen `[code_intel] python_resolver`
//! mode in this process, writes one row per edge (`path`, `use_start`, `use_end`, `def_start`,
//! `def_end`) to `--out` and its run line (`engine`, `wall_ms`, `peak_rss_kb`, `files`,
//! `failed_files`, `edges`) to `--out` with a `.run` suffix. A file counts as failed when its facts
//! carry a degradation reason. Run each engine in its own process: RSS is a high-water mark.
//!
//! `compare` grades the two runs with `intel::edge_diff` and writes one TSV per class, the
//! `attribute_only_a.tsv` and `attribute_only_b.tsv` splits of the single-engine classes (the use
//! follows a dot), `summary.tsv`, and with `--sample N` a `sample_<class>.tsv` of N rows per
//! class drawn with the seed. A sample row ends with the source line of the use, so keep the output
//! directory off shared storage when `--root` is private code.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use basemind::config::PythonResolver;
use basemind::intel::edge_diff::{Disagreements, EdgeClass, EngineRun, write_rows, write_summary};
use basemind::intel::model::ResolvedEdge;
use basemind::intel::{python_resolver, resolve};

const SKIPPED_DIRS: [&str; 6] = [".git", "node_modules", ".venv", "venv", "__pycache__", "target"];

fn main() {
    if let Err(message) = real_main() {
        eprintln!("python_resolver_dump: {message}");
        std::process::exit(2);
    }
}

fn real_main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, rest) = args.split_first().ok_or("usage: run | compare (see the file header)")?;
    let flag = |name: &str| {
        rest.iter()
            .position(|arg| arg == name)
            .and_then(|at| rest.get(at + 1))
            .map(String::as_str)
    };
    let required = |name: &str| flag(name).ok_or_else(|| format!("missing {name}"));
    match command.as_str() {
        "run" => run(
            required("--engine")?,
            Path::new(required("--root")?),
            Path::new(required("--out")?),
        ),
        "compare" => {
            let sampling = flag("--sample")
                .map(|n| n.parse::<usize>().map_err(|e| format!("--sample: {e}")))
                .transpose()?
                .map(|count| {
                    flag("--seed")
                        .map_or(Ok(11), |n| n.parse::<u64>().map_err(|e| format!("--seed: {e}")))
                        .map(|seed| (count, seed))
                })
                .transpose()?;
            let names = (required("--a-name")?, required("--b-name")?);
            compare(
                Path::new(required("--root")?),
                (Path::new(required("--a")?), Path::new(required("--b")?)),
                names,
                Path::new(required("--out")?),
                sampling,
            )
        }
        other => Err(format!("unknown command {other:?}")),
    }
}

fn parse_engine(name: &str) -> Result<PythonResolver, String> {
    match name {
        "stackgraph" => Ok(PythonResolver::Stackgraph),
        "hybrid" => Ok(PythonResolver::Hybrid),
        "ty" => Ok(PythonResolver::Ty),
        other => Err(format!("unknown engine {other:?}: stackgraph, hybrid or ty")),
    }
}

fn python_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let skipped = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| SKIPPED_DIRS.contains(&name));
            if skipped {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "py") {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// This process's resident set in KiB, read through `ps`; a lower bound of the peak.
fn rss_kb() -> u64 {
    std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .and_then(|output| String::from_utf8_lossy(&output.stdout).trim().parse().ok())
        .unwrap_or(0)
}

fn run(engine_name: &str, root: &Path, out: &Path) -> Result<(), String> {
    let engine = parse_engine(engine_name)?;
    if python_resolver::configure(engine) != engine {
        return Err(format!(
            "this build cannot run {engine_name}: build with --features code-intel-ty"
        ));
    }
    let _ = basemind::lang::ensure_grammars();
    let started = Instant::now();
    let (mut files, mut failed, mut edges, mut rows) = (0usize, 0usize, 0usize, String::new());
    for path in python_files(root)? {
        let source = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let facts = resolve::resolve_file("python", &path, &source, true);
        files += 1;
        failed += usize::from(facts.degraded_reason.is_some());
        edges += facts.intra.len();
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        for edge in &facts.intra {
            let _ = writeln!(
                rows,
                "{relative}\t{}\t{}\t{}\t{}",
                edge.use_start, edge.use_end, edge.def_start, edge.def_end
            );
        }
    }
    std::fs::write(out, rows).map_err(|e| format!("{}: {e}", out.display()))?;
    let line = format!(
        "{engine_name}\t{}\t{}\t{files}\t{failed}\t{edges}\n",
        started.elapsed().as_millis(),
        rss_kb()
    );
    std::fs::write(out.with_extension("run"), &line).map_err(|e| e.to_string())?;
    print!("{line}");
    Ok(())
}

type FileEdges = BTreeMap<String, Vec<ResolvedEdge>>;

fn read_edges(path: &Path) -> Result<FileEdges, String> {
    let mut by_file = FileEdges::new();
    for row in std::fs::read_to_string(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .lines()
    {
        let fields: Vec<&str> = row.split('\t').collect();
        let [file, use_start, use_end, def_start, def_end] = fields.as_slice() else {
            return Err(format!("{}: malformed row {row:?}", path.display()));
        };
        let number = |field: &str| field.parse::<u32>().map_err(|e| format!("{row:?}: {e}"));
        by_file.entry((*file).to_string()).or_default().push(ResolvedEdge {
            use_start: number(use_start)?,
            use_end: number(use_end)?,
            def_start: number(def_start)?,
            def_end: number(def_end)?,
        });
    }
    Ok(by_file)
}

fn read_run(path: &Path, name: &str) -> Result<EngineRun, String> {
    let line = std::fs::read_to_string(path.with_extension("run")).map_err(|e| format!("{}: {e}", path.display()))?;
    let fields: Vec<&str> = line.trim().split('\t').collect();
    let [_, wall_ms, peak_rss_kb, files, failed_files, edges] = fields.as_slice() else {
        return Err(format!("{}: malformed run line", path.display()));
    };
    let number = |field: &str| field.parse::<u64>().map_err(|e| e.to_string());
    Ok(EngineRun {
        engine: name.to_string(),
        wall_ms: number(wall_ms)?,
        peak_rss_kb: number(peak_rss_kb)?,
        files: usize::try_from(number(files)?).unwrap_or(0),
        failed_files: usize::try_from(number(failed_files)?).unwrap_or(0),
        edges: usize::try_from(number(edges)?).unwrap_or(0),
    })
}

/// True when the use at `use_start` follows a dot: the shape of an attribute access.
fn follows_dot(source: &str, use_start: u32) -> bool {
    source
        .get(..use_start as usize)
        .is_some_and(|before| before.trim_end_matches([' ', '\t']).ends_with('.'))
}

fn compare(
    root: &Path,
    (a_path, b_path): (&Path, &Path),
    (a_name, b_name): (&str, &str),
    out: &Path,
    sampling: Option<(usize, u64)>,
) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let (a, b) = (read_edges(a_path)?, read_edges(b_path)?);
    let mut diff = Disagreements::default();
    for path in a.keys().chain(b.keys()).collect::<std::collections::BTreeSet<_>>() {
        diff.add_file(
            path,
            a.get(path).map_or(&[][..], Vec::as_slice),
            b.get(path).map_or(&[][..], Vec::as_slice),
        );
    }
    let write = |name: String, text: String| std::fs::write(out.join(name), text).map_err(|e| e.to_string());
    for class in EdgeClass::ALL {
        write(format!("{}.tsv", class.as_str()), write_rows(&diff.rows(class)))?;
        if let Some((count, seed)) = sampling {
            write(
                format!("sample_{}.tsv", class.as_str()),
                sample_text(root, &diff, class, count, seed),
            )?;
        }
    }
    let mut summary = write_summary(&[read_run(a_path, a_name)?, read_run(b_path, b_name)?], &diff);
    for class in [EdgeClass::OnlyA, EdgeClass::OnlyB] {
        let (attributes, names): (Vec<_>, Vec<_>) = diff.rows(class).into_iter().partition(|row| {
            let edge = row.a.as_ref().or(row.b.as_ref());
            edge.zip(std::fs::read_to_string(root.join(&row.path)).ok())
                .is_some_and(|(edge, text)| follows_dot(&text, edge.use_start))
        });
        let _ = writeln!(
            summary,
            "{}_attribute\t{}\n{}_name\t{}",
            class.as_str(),
            attributes.len(),
            class.as_str(),
            names.len()
        );
        write(format!("attribute_{}.tsv", class.as_str()), write_rows(&attributes))?;
    }
    write("summary.tsv".to_string(), summary.clone())?;
    print!("{summary}");
    Ok(())
}

fn sample_text(root: &Path, diff: &Disagreements, class: EdgeClass, count: usize, seed: u64) -> String {
    let rows = diff.sample(class, count, seed);
    let mut text = write_rows(&rows);
    text.push_str("# source lines, in row order\n");
    for row in rows {
        let line = row
            .a
            .as_ref()
            .or(row.b.as_ref())
            .and_then(|edge| {
                let source = std::fs::read_to_string(root.join(&row.path)).ok()?;
                let before = source.get(..edge.use_start as usize)?;
                source
                    .lines()
                    .nth(before.matches('\n').count())
                    .map(|line| line.trim().to_string())
            })
            .unwrap_or_default();
        let _ = writeln!(text, "# {}: {line}", row.path);
    }
    text
}
