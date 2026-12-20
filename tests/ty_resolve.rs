//! The scan-level behaviour of `[code_intel] python_resolver = "hybrid"` (#770, #771): a change of
//! mode rewrites the Python resolution blobs and leaves the TypeScript ones alone; under `hybrid` a
//! rescan with nothing changed runs no resolve pass and a rescan that changed two files re-resolves
//! only those, with the same rows as a scan from scratch; and a use of an imported name binds across
//! files through the join, which is what grades it `imported`.
//!
//! A case skips (rather than fails) when a grammar cannot be fetched.
#![cfg(all(feature = "code-intel-ty", feature = "code-intel-js"))]

use std::fs;
use std::path::Path;
use std::time::SystemTime;

use basemind::config::{ConfigV1, PythonResolver};
use basemind::intel::model::{FileResolvedRefs, ResolveEngine};
use basemind::intel::resolve_state::{ResolveMode, WholesaleReason};
use basemind::path::RelPath;
use basemind::scanner::{EmbedMode, ScanReport, ScanSource, scan};
use basemind::store::{Store, VIEW_WORKING};

const LIB: &str = "def helper():\n    return 1\n";
const LIB_MOVED: &str = "PAD = 0\n\ndef helper():\n    return PAD + 1\n";
const APP: &str = "from lib import helper\n\nvalue = helper()\n";
const FILLER_EDITED: &str = "F0 = 10\n";
const UTIL_TS: &str = "export const answer = 1;\n";
const MAIN_TS: &str = "import { answer } from './util';\nexport const doubled = answer * 2;\n";

const PYTHON_TREE: [(&str, &str); 7] = [
    ("lib.py", LIB),
    ("app.py", APP),
    ("f0.py", "F0 = 0\n"),
    ("f1.py", "F1 = 1\n"),
    ("f2.py", "F2 = 2\n"),
    ("f3.py", "F3 = 3\n"),
    ("f4.py", "F4 = 4\n"),
];

/// The resolver's input recording is process-wide, and so is the Python mode of a scan: the tests of
/// this file take turns.
fn one_scan_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn config(mode: PythonResolver) -> ConfigV1 {
    let mut cfg = ConfigV1::with_defaults();
    cfg.documents.embed = false;
    cfg.code_search.embed = false;
    cfg.code_intel.python_resolver = mode;
    cfg.scan.incremental_resolve_max = 5;
    cfg
}

/// `body` under a first line naming the case, so the content-addressed blob namespace of the process
/// never serves a blob another test wrote.
fn stamped(case: &str, rel: &str, body: &str) -> String {
    let marker = if rel.ends_with(".py") { "#" } else { "//" };
    format!("{marker} ty-resolve {case}\n{body}")
}

fn write(root: &Path, case: &str, rel: &str, body: &str) {
    fs::write(root.join(rel), stamped(case, rel, body)).unwrap();
}

fn scan_with(root: &Path, store: &mut Store, mode: PythonResolver) -> ScanReport {
    scan(
        root,
        store,
        &config(mode),
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap()
}

fn rows(store: &Store) -> Vec<(&'static str, Vec<u8>, Vec<u8>)> {
    store.index_db.as_ref().unwrap().resolution_rows().unwrap()
}

fn hash_of(store: &Store, rel: &str) -> String {
    store.lookup(rel).expect("indexed").hash_hex.to_string()
}

fn facts_of(store: &Store, rel: &str) -> FileResolvedRefs {
    store
        .read_resolved_by_hex(&hash_of(store, rel))
        .unwrap()
        .expect("a resolution blob")
}

/// The bytes and modification time of a file's resolution blob.
fn blob_of(store: &Store, rel: &str) -> (Vec<u8>, SystemTime) {
    let path = store.blob_path_rref_hex(&hash_of(store, rel));
    (
        fs::read(&path).unwrap(),
        fs::metadata(&path).unwrap().modified().unwrap(),
    )
}

fn grammars_missing(store: &Store, probes: &[&str]) -> bool {
    let missing = probes.iter().any(|rel| store.lookup(rel).is_none());
    if missing {
        basemind::testing::unavailable("BASEMIND_TEST_ALLOW_NO_GRAMMAR", "a grammar of the tree is unavailable");
    }
    missing
}

#[test]
fn switching_the_python_resolver_rewrites_python_rows_and_leaves_typescript_rows_alone() {
    let _turn = one_scan_at_a_time();
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let case = "switch";
    for (rel, body) in [
        ("lib.py", LIB),
        ("app.py", APP),
        ("util.ts", UTIL_TS),
        ("main.ts", MAIN_TS),
    ] {
        write(&root, case, rel, body);
    }
    let mut store = Store::open(&root, VIEW_WORKING).unwrap();

    scan_with(&root, &mut store, PythonResolver::Stackgraph);
    if grammars_missing(&store, &["lib.py", "app.py", "util.ts", "main.ts"]) {
        return;
    }
    let python_before = facts_of(&store, "app.py");
    assert_eq!(python_before.python_resolver, PythonResolver::Stackgraph);
    assert_eq!(python_before.engine, Some(ResolveEngine::Stackgraph));
    let python_blob_before = blob_of(&store, "app.py");
    let typescript_blob_before = blob_of(&store, "main.ts");
    let typescript_facts_before = facts_of(&store, "main.ts");
    assert_eq!(typescript_facts_before.python_resolver, PythonResolver::default());

    let report = scan_with(&root, &mut store, PythonResolver::Hybrid);

    assert_eq!(
        report.resolve_mode,
        Some(ResolveMode::Wholesale(WholesaleReason::ResolverChanged)),
        "a new Python mode is a new resolver build"
    );
    let python_after = facts_of(&store, "app.py");
    assert_eq!(python_after.python_resolver, PythonResolver::Hybrid);
    assert_eq!(python_after.engine, Some(ResolveEngine::TyStackgraph));
    assert_ne!(
        blob_of(&store, "app.py").0,
        python_blob_before.0,
        "the Python blob was rewritten"
    );
    assert_eq!(
        blob_of(&store, "main.ts"),
        typescript_blob_before,
        "the TypeScript blob was served from the cache: same bytes, never written again"
    );
    assert_eq!(facts_of(&store, "main.ts"), typescript_facts_before);
}

#[test]
fn a_hybrid_python_rescan_with_nothing_changed_runs_no_resolve_pass() {
    let _turn = one_scan_at_a_time();
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (rel, body) in PYTHON_TREE {
        write(&root, "unchanged", rel, body);
    }
    let mut store = Store::open(&root, VIEW_WORKING).unwrap();
    let first = scan_with(&root, &mut store, PythonResolver::Hybrid);
    if grammars_missing(&store, &["lib.py", "app.py"]) {
        return;
    }
    assert_eq!(
        first.resolve_mode,
        Some(ResolveMode::Wholesale(WholesaleReason::FirstScan))
    );
    let before = rows(&store);

    let second = scan_with(&root, &mut store, PythonResolver::Hybrid);

    assert_eq!(second.stats.updated, 0, "no file is read again");
    assert_eq!(second.resolve_mode, Some(ResolveMode::Skipped));
    assert_eq!(rows(&store), before);
}

#[test]
fn a_hybrid_python_rescan_changing_two_files_resolves_those_and_matches_a_scan_from_scratch() {
    let _turn = one_scan_at_a_time();
    basemind::store::init_isolated_cache();
    let case = "two-files";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (rel, body) in PYTHON_TREE {
        write(&root, case, rel, body);
    }
    let mut store = Store::open(&root, VIEW_WORKING).unwrap();
    scan_with(&root, &mut store, PythonResolver::Hybrid);
    if grammars_missing(&store, &["lib.py", "app.py"]) {
        return;
    }
    let before = rows(&store);
    write(&root, case, "lib.py", LIB_MOVED);
    write(&root, case, "f0.py", FILLER_EDITED);

    let report = scan_with(&root, &mut store, PythonResolver::Hybrid);

    assert_eq!(report.stats.updated, 2, "exactly the changed files are read");
    assert_eq!(report.resolve_mode, Some(ResolveMode::Incremental));
    assert_eq!(
        facts_of(&store, "lib.py").python_resolver,
        PythonResolver::Hybrid,
        "the changed file was resolved under the mode in force"
    );
    let after = rows(&store);
    assert_ne!(before, after, "the edit moves the resolution rows");

    let fresh_dir = tempfile::tempdir().unwrap();
    for (rel, body) in PYTHON_TREE {
        let body = match rel {
            "lib.py" => LIB_MOVED,
            "f0.py" => FILLER_EDITED,
            _ => body,
        };
        write(fresh_dir.path(), case, rel, body);
    }
    let mut fresh = Store::open(fresh_dir.path(), VIEW_WORKING).unwrap();
    scan_with(fresh_dir.path(), &mut fresh, PythonResolver::Hybrid);
    assert!(
        after == rows(&fresh),
        "the scoped pass's rows diverged from a scan from scratch of the same tree"
    );
}

#[test]
fn a_use_of_an_imported_python_name_binds_across_files_under_hybrid() {
    let _turn = one_scan_at_a_time();
    basemind::store::init_isolated_cache();
    let case = "imported";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, case, "lib.py", LIB);
    write(&root, case, "app.py", APP);
    let mut store = Store::open(&root, VIEW_WORKING).unwrap();
    scan_with(&root, &mut store, PythonResolver::Hybrid);
    if grammars_missing(&store, &["lib.py", "app.py"]) {
        return;
    }
    let lib = stamped(case, "lib.py", LIB);
    let app = stamped(case, "app.py", APP);
    let def_start = u32::try_from(lib.find("def helper").unwrap() + "def ".len()).unwrap();
    let import_start = u32::try_from(app.find("import helper").unwrap() + "import ".len()).unwrap();
    let use_start = u32::try_from(app.find("= helper()").unwrap() + "= ".len()).unwrap();
    let facts = facts_of(&store, "app.py");
    assert_eq!(facts.engine, Some(ResolveEngine::TyStackgraph));
    assert!(
        facts.imports.iter().any(|import| import.local_start == import_start),
        "the import binding is at {import_start}: {:?}",
        facts.imports
    );
    assert!(
        facts
            .intra
            .iter()
            .any(|edge| (edge.use_start, edge.def_start) == (use_start, import_start)),
        "ty binds the use to the import binding: {:?}",
        facts.intra
    );

    let found = basemind::query::definition_of(&store, &RelPath::from("app.py"), use_start);

    assert_eq!(
        found,
        Some((RelPath::from("lib.py"), def_start)),
        "the join lands in the other file: a definition in another file than the use is what grades `imported`"
    );
}
