//! The failure arms of the ty engine (#770): a panic inside ty, a database that cannot be built and
//! a module that cannot be loaded each degrade the one file as `error`, and a determinism check
//! across separate processes. The arms are reached through the `#[cfg(test)]` hooks of
//! [`super::super::ty_db::seam`]; each hook is thread-local and one-shot.

use std::process::{Command, Stdio};

use super::super::ty_db::{TyDb, seam};
use super::tests::locate;
use super::*;

const PROCESSES: usize = 12;

/// Set in the child process of the determinism test, never in a normal run.
const CHILD_MARKER: &str = "BASEMIND_TY_DETERMINISM_CHILD";

/// Precedes the edges a child prints, so the parent finds them among the harness's own lines.
const EDGES_PREFIX: &str = "TY-EDGES ";

/// A file with names bound by two definitions (a loop-carried one and both arms of an import), so
/// the order ty lists a use's definitions in is part of what the processes must agree on.
const DETERMINISM_SOURCE: &str = "try:\n    import ujson as json\nexcept ImportError:\n    import json\n\nclass Box:\n    LIMIT = 3\n\n    def __init__(self):\n        self.items = []\n\n    def total(self, rows):\n        total = 0\n        for row in rows:\n            total = total + row\n        return total + self.LIMIT + len(self.items)\n\ndef dump(box: Box):\n    return json.dumps(box.total([1, 2]))\n";

fn lease_discards() -> usize {
    seam::DISCARDED.get()
}

#[test]
fn a_panic_inside_ty_degrades_the_file_as_error_and_discards_the_database() {
    seam::DISCARDED.set(0);
    seam::PANIC_IN_QUERY.set(true);

    let outcome = TyNameEngine.resolve_names(b"panicking = 1\nprint(panicking)\n");

    assert_eq!(outcome, Err(DegradedReason::Error));
    assert_eq!(lease_discards(), 1, "the database that unwound is dropped, not pooled");
    assert!(!seam::PANIC_IN_QUERY.get(), "the hook fired exactly once");
}

#[test]
fn the_file_after_a_panic_is_answered_by_another_database() {
    seam::PANIC_IN_QUERY.set(true);
    assert_eq!(
        TyNameEngine.resolve_names(b"before = 1\nprint(before)\n"),
        Err(DegradedReason::Error)
    );
    seam::DISCARDED.set(0);
    let source = "after = 1\nprint(after)\n";

    let edges = TyNameEngine.resolve_names(source.as_bytes()).expect("ty resolves");

    assert_eq!(
        edges
            .iter()
            .map(|edge| ((edge.use_start, edge.use_end), (edge.def_start, edge.def_end)))
            .collect::<Vec<_>>(),
        vec![(
            locate(source, "print(after)", "after", 0),
            locate(source, "after = 1", "after", 0)
        )]
    );
    assert_eq!(lease_discards(), 0, "a database that answered is given back");
}

#[test]
fn a_database_ty_cannot_build_degrades_the_file_as_error_and_frees_its_slot() {
    seam::FAIL_NEW.set(true);

    let outcome = TyNameEngine.resolve_names(b"unbuildable = 1\nprint(unbuildable)\n");

    assert_eq!(outcome, Err(DegradedReason::Error));
    assert!(!seam::FAIL_NEW.get(), "the hook fired exactly once");
    let source = "built = 1\nprint(built)\n";
    assert_eq!(
        TyNameEngine
            .resolve_names(source.as_bytes())
            .expect("a later file")
            .len(),
        1,
        "the failed build left no slot taken"
    );
}

#[test]
fn a_module_ty_cannot_load_degrades_the_file_as_error_and_keeps_the_database() {
    seam::DISCARDED.set(0);
    seam::FAIL_LOAD.set(true);

    let outcome = TyNameEngine.resolve_names(b"unloadable = 1\nprint(unloadable)\n");

    assert_eq!(outcome, Err(DegradedReason::Error));
    assert!(!seam::FAIL_LOAD.get(), "the hook fired exactly once");
    assert_eq!(lease_discards(), 0, "a load failure does not poison the database");
}

#[test]
fn the_database_constructors_report_a_failure_as_none() {
    seam::FAIL_NEW.set(true);
    assert!(TyDb::new().is_none());
    let mut db = TyDb::new().expect("the hook is spent");

    seam::FAIL_LOAD.set(true);
    assert!(db.load_module("x = 1\n").is_none());
    assert!(db.load_module("x = 1\n").is_some(), "the hook is spent");
}

fn edges_line() -> String {
    let spans = |edges: Vec<ResolvedEdge>| {
        edges
            .iter()
            .map(|edge| (edge.use_start, edge.use_end, edge.def_start, edge.def_end))
            .collect::<Vec<_>>()
    };
    let source = DETERMINISM_SOURCE.as_bytes();
    format!(
        "{:?} {:?}",
        spans(TyNameEngine.resolve_names(source).expect("names")),
        spans(TyNameEngine.resolve_attributes(source).expect("attributes"))
    )
}

/// The body of the child process: prints the edges when run by the parent, does nothing otherwise.
#[test]
fn determinism_child_prints_its_edges() {
    if std::env::var_os(CHILD_MARKER).is_none() {
        return;
    }
    println!("{EDGES_PREFIX}{}", edges_line());
}

#[test]
fn separate_processes_resolve_a_file_to_identical_edges() {
    if std::env::var_os(CHILD_MARKER).is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("this test binary");
    let (_, test_path) = module_path!().split_once("::").expect("a crate-qualified module path");
    let child = format!("{test_path}::determinism_child_prints_its_edges");
    let runs: Vec<String> = (0..PROCESSES)
        .map(|run| {
            let output = Command::new(&exe)
                .args(["--exact", &child, "--nocapture", "--test-threads=1"])
                .env(CHILD_MARKER, "1")
                .stdin(Stdio::null())
                .output()
                .expect("spawn the test binary");
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(output.status.success(), "run {run} failed: {stdout}");
            stdout
                .lines()
                .find_map(|line| line.split_once(EDGES_PREFIX).map(|(_, edges)| edges.to_string()))
                .unwrap_or_else(|| panic!("run {run} printed no edges (child test not run?): {stdout}"))
        })
        .collect();

    assert_ne!(runs[0], "[] []", "the fixture resolves to edges");
    for (run, edges) in runs.iter().enumerate() {
        assert_eq!(edges, &runs[0], "process {run} disagrees with process 0");
    }
}
