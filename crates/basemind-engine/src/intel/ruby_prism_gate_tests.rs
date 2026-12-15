//! Precision gate for the prism Ruby engine (#989): opt-in, because it reads two public Rails apps.
//!
//! `BASEMIND_RUBY_GATE_APPS` lists the app checkouts, separated like `PATH`. For each app the test
//! resolves every `.rb` file under it, collects the intra-file edges and the cross-file constant
//! edges (an import joined to a file through the Zeitwerk roots), takes 40 of them at an even stride
//! and counts the wrong ones. An edge is wrong when its target does not carry the name the reference
//! spells: the name-matching oracle. `BASEMIND_RUBY_GATE_REPORT` names a file the sample is written
//! to (one tab-separated row per edge) for the review against trekr; `BASEMIND_RUBY_GATE_WRONG`
//! names a file of extra sample ids (`<app>#<n>`, one per line) a reviewer judged wrong. The gate
//! passes when each app has at most [`MAX_WRONG`] wrong edges out of [`SAMPLE`].
//!
//! Run: `scripts/ruby_gate.sh <app> <app>` (see `docs/manual/resolution.md`).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::*;
use crate::intel::resolver::ProbeSet;
use crate::intel::resolver::ruby::RubyResolver as AutoloadResolver;

/// Edges sampled per app.
const SAMPLE: usize = 40;
/// Wrong edges tolerated per app.
const MAX_WRONG: usize = 1;
/// The autoload roots of a Rails app.
const ROOTS: [&str; 6] = [
    "app/models",
    "app/controllers",
    "app/helpers",
    "app/services",
    "app/jobs",
    "lib",
];

/// One sampled edge, for the report and the verdict.
struct Edge {
    id: String,
    file: String,
    line: usize,
    reference: String,
    target: String,
    ok: bool,
}

fn ruby_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir() {
                if name != ".git" && name != "node_modules" && name != "vendor" {
                    stack.push(path);
                }
            } else if path.extension().is_some_and(|ext| ext == "rb") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// The identifier a span names: its last `::` segment without a sigil or a predicate, bang or setter suffix.
fn name_of(text: &str) -> &str {
    let last = text.rsplit("::").next().unwrap_or(text);
    last.trim_start_matches(['@', '$', ':', '.'])
        .trim_end_matches(['?', '!', '='])
}

fn text(source: &[u8], start: u32, end: u32) -> String {
    let bytes = source.get(start as usize..end as usize).unwrap_or_default();
    String::from_utf8_lossy(bytes).into_owned()
}

fn line_of(source: &[u8], offset: u32) -> usize {
    source[..(offset as usize).min(source.len())]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        + 1
}

/// Every edge of the app as `(file, line, reference, target, ok)`, in a stable order.
fn edges_of(app: &Path) -> Vec<(String, usize, String, String, bool)> {
    let roots: Vec<String> = ROOTS.iter().map(|root| (*root).to_string()).collect();
    let resolver = AutoloadResolver::with_roots(roots);
    let mut edges = Vec::new();
    for path in ruby_files(app) {
        let Ok(source) = std::fs::read(&path) else { continue };
        let Ok(refs) = resolve(&source) else { continue };
        let rel = path
            .strip_prefix(app)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        for edge in &refs.intra {
            let reference = text(&source, edge.use_start, edge.use_end);
            let target = text(&source, edge.def_start, edge.def_end);
            let ok = !name_of(&reference).is_empty() && name_of(&reference) == name_of(&target);
            edges.push((rel.clone(), line_of(&source, edge.use_start), reference, target, ok));
        }
        let mut joined = BTreeSet::new();
        let constants = refs.imports.iter().filter(|import| {
            import
                .imported
                .as_deref()
                .is_some_and(|name| !name.contains(['#', '.']))
        });
        for import in constants {
            if joined.contains(&import.local_start) {
                continue;
            }
            let mut probes = ProbeSet::default();
            let Some(hit) = resolver.resolve(app, &rel, import, &mut probes) else {
                continue;
            };
            let Some(hit) = hit.as_str().map(str::to_string) else {
                continue;
            };
            joined.insert(import.local_start);
            let Ok(target_source) = std::fs::read(app.join(&hit)) else {
                continue;
            };
            let exports: BTreeSet<String> = resolve(&target_source)
                .map(|target| target.exports.into_iter().map(|export| export.name).collect())
                .unwrap_or_default();
            let ok = namespace_prefixes(&import.specifier).any(|prefix| exports.contains(&prefix));
            edges.push((
                rel.clone(),
                line_of(&source, import.local_start),
                import.specifier.clone(),
                hit,
                ok,
            ));
        }
    }
    edges
}

/// `A::B::C`, `A::B`, `A`: a constant resolved to the file of an enclosing namespace is still right.
fn namespace_prefixes(specifier: &str) -> impl Iterator<Item = String> + '_ {
    let segments: Vec<&str> = specifier.trim_start_matches("::").split("::").collect();
    (1..=segments.len())
        .rev()
        .map(move |length| segments[..length].join("::"))
}

fn sample(app_name: &str, edges: Vec<(String, usize, String, String, bool)>) -> Vec<Edge> {
    let stride = (edges.len() / SAMPLE).max(1);
    edges
        .into_iter()
        .step_by(stride)
        .take(SAMPLE)
        .enumerate()
        .map(|(index, (file, line, reference, target, ok))| Edge {
            id: format!("{app_name}#{index}"),
            file,
            line,
            reference,
            target,
            ok,
        })
        .collect()
}

fn reviewer_wrong(path: Option<String>) -> BTreeSet<String> {
    path.and_then(|path| std::fs::read_to_string(path).ok())
        .map(|body| {
            body.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn the_name_of_a_reference_drops_its_namespace_sigil_and_suffix() {
    assert_eq!(name_of("Billing::Invoice"), "Invoice");
    assert_eq!(name_of("@total"), "total");
    assert_eq!(name_of("save!"), "save");
    assert_eq!(name_of("valid?"), "valid");
}

#[test]
fn a_constant_resolved_to_a_namespace_file_is_right() {
    let prefixes: Vec<String> = namespace_prefixes("::Billing::Plan").collect();
    assert_eq!(prefixes, ["Billing::Plan", "Billing"]);
}

#[test]
#[ignore = "opt-in: needs BASEMIND_RUBY_GATE_APPS, see docs/manual/resolution.md"]
fn the_prism_engine_is_at_most_one_wrong_in_forty_sampled_edges_per_app() {
    let apps =
        std::env::var_os("BASEMIND_RUBY_GATE_APPS").expect("BASEMIND_RUBY_GATE_APPS lists two Rails app checkouts");
    let apps: Vec<PathBuf> = std::env::split_paths(&apps).collect();
    assert!(apps.len() >= 2, "the gate needs two apps, got {}", apps.len());
    let extra_wrong = reviewer_wrong(std::env::var("BASEMIND_RUBY_GATE_WRONG").ok());
    let mut report = String::from("id\tfile\tline\treference\ttarget\tname_match\n");
    let mut failures = Vec::new();
    for app in &apps {
        let name = app
            .file_name()
            .map_or_else(|| "app".to_string(), |name| name.to_string_lossy().into_owned());
        let edges = edges_of(app);
        assert!(
            edges.len() >= SAMPLE,
            "{name}: only {} edges, the sample needs {SAMPLE}",
            edges.len()
        );
        let picked = sample(&name, edges);
        let wrong = picked
            .iter()
            .filter(|edge| !edge.ok || extra_wrong.contains(&edge.id))
            .count();
        for edge in &picked {
            let _ = writeln!(
                report,
                "{}\t{}\t{}\t{}\t{}\t{}",
                edge.id, edge.file, edge.line, edge.reference, edge.target, edge.ok
            );
        }
        if wrong > MAX_WRONG {
            failures.push(format!("{name}: {wrong} wrong in {SAMPLE}"));
        }
    }
    if let Ok(path) = std::env::var("BASEMIND_RUBY_GATE_REPORT") {
        std::fs::write(&path, &report).unwrap_or_else(|err| panic!("write {path}: {err}"));
    }
    assert!(failures.is_empty(), "precision gate failed: {failures:?}\n{report}");
}
