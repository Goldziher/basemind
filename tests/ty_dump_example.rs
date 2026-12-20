//! `examples/python_resolver_dump.rs` end to end on a synthetic tree (#772): `run` once per engine,
//! then `compare`, and the summary the measurement protocol reads. The grading library
//! (`intel::edge_diff`) has its own tests; this covers what the example adds around it: the run
//! lines, the TSV rows, the attribute/name split and the summary layout.
//!
//! Needs the example built with `--features code-intel-ty` (`cargo build --example
//! python_resolver_dump`); a missing binary fails the test rather than skipping it.
#![cfg(feature = "code-intel-ty")]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const RUN_HEADER: &str = "engine\twall_ms\tpeak_rss_kb\tfiles\tfailed_files\tedges";
const CLASSES: [&str; 5] = ["both", "only_a", "only_b", "same_use_different_def", "range_only"];

const SHAPES: &str = "class Shape:\n    def area(self):\n        return 1\n\n    def double(self):\n        return self.area() * 2\n\nunit = Shape()\nprint(unit.double())\n";
const HELPERS: &str =
    "def scale(value, factor):\n    result = value * factor\n    return result\n\ntotal = scale(2, 3)\nprint(total)\n";

fn example() -> PathBuf {
    let exe = std::env::current_exe().expect("this test binary");
    let name = format!("python_resolver_dump{}", std::env::consts::EXE_SUFFIX);
    // The test binary sits in `deps/` or, with a separate build directory, under `build/<pkg>/<hash>/`;
    // the example is in `examples/` of the profile directory above either.
    exe.ancestors()
        .map(|dir| dir.join("examples").join(&name))
        .find(|binary| binary.is_file())
        .unwrap_or_else(|| {
            panic!(
                "{name} is missing under any parent of {}: build it with `cargo build --example python_resolver_dump --features code-intel-ty`",
                exe.display()
            )
        })
}

fn dump(args: &[&str]) -> String {
    let output = Command::new(example()).args(args).output().expect("spawn the example");
    assert!(
        output.status.success(),
        "python_resolver_dump {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn columns(line: &str) -> Vec<&str> {
    line.split('\t').collect()
}

fn count(text: &str, class: &str) -> usize {
    text.lines()
        .find_map(|line| line.strip_prefix(&format!("{class}\t")))
        .unwrap_or_else(|| panic!("no `{class}` line in {text:?}"))
        .parse()
        .expect("a count")
}

#[test]
fn the_dump_example_writes_run_lines_rows_and_a_summary_over_a_synthetic_tree() {
    let tree = tempfile::tempdir().unwrap();
    fs::create_dir(tree.path().join("pkg")).unwrap();
    fs::write(tree.path().join("shapes.py"), SHAPES).unwrap();
    fs::write(tree.path().join("pkg").join("helpers.py"), HELPERS).unwrap();
    let out = tempfile::tempdir().unwrap();
    let root = tree.path().to_str().unwrap();
    let (a, b) = (out.path().join("stackgraph.tsv"), out.path().join("hybrid.tsv"));

    let run_a = dump(&[
        "run",
        "--engine",
        "stackgraph",
        "--root",
        root,
        "--out",
        a.to_str().unwrap(),
    ]);
    let run_b = dump(&[
        "run",
        "--engine",
        "hybrid",
        "--root",
        root,
        "--out",
        b.to_str().unwrap(),
    ]);

    let (line_a, line_b) = (columns(run_a.trim_end()), columns(run_b.trim_end()));
    assert_eq!((line_a.len(), line_b.len()), (6, 6), "a run line has six columns");
    assert_eq!((line_a[0], line_b[0]), ("stackgraph", "hybrid"));
    assert_eq!((line_a[3], line_b[3]), ("2", "2"), "both Python files were resolved");
    if line_a[4] != "0" {
        basemind::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            "the python stack-graph rules are unavailable",
        );
        return;
    }
    assert_eq!(line_b[4], "0", "no file degraded under hybrid");
    let rows_a = fs::read_to_string(&a).unwrap();
    let rows_b = fs::read_to_string(&b).unwrap();
    assert_eq!(line_a[5].parse::<usize>().unwrap(), rows_a.lines().count());
    assert_eq!(line_b[5].parse::<usize>().unwrap(), rows_b.lines().count());
    assert!(
        rows_a.lines().all(|row| columns(row).len() == 5),
        "a row is path, use_start, use_end, def_start, def_end: {rows_a}"
    );

    let compare_out = out.path().join("compare");
    let printed = dump(&[
        "compare",
        "--root",
        root,
        "--a",
        a.to_str().unwrap(),
        "--b",
        b.to_str().unwrap(),
        "--a-name",
        "stackgraph",
        "--b-name",
        "hybrid",
        "--out",
        compare_out.to_str().unwrap(),
    ]);

    let summary = fs::read_to_string(compare_out.join("summary.tsv")).unwrap();
    assert_eq!(printed, summary, "the summary is printed as written");
    let lines: Vec<&str> = summary.lines().collect();
    assert_eq!(lines[0], RUN_HEADER);
    assert_eq!((columns(lines[1])[0], columns(lines[1]).len()), ("stackgraph", 6));
    assert_eq!((columns(lines[2])[0], columns(lines[2]).len()), ("hybrid", 6));
    assert_eq!(lines[3], "class\tcount");
    assert_eq!(
        lines[4..9].iter().map(|line| columns(line)[0]).collect::<Vec<_>>(),
        CLASSES,
        "one line per class, in the documented order"
    );
    assert_eq!(
        lines[9..].iter().map(|line| columns(line)[0]).collect::<Vec<_>>(),
        ["only_a_attribute", "only_a_name", "only_b_attribute", "only_b_name"],
        "the single-engine classes are split into attribute and name uses"
    );
    let (both, only_a, only_b) = (
        count(&summary, "both"),
        count(&summary, "only_a"),
        count(&summary, "only_b"),
    );
    let (differ, range) = (count(&summary, "same_use_different_def"), count(&summary, "range_only"));
    assert_eq!(
        both + only_a + differ + range,
        rows_a.lines().count(),
        "every edge of A is graded once"
    );
    assert_eq!(
        both + only_b + differ + range,
        rows_b.lines().count(),
        "every edge of B is graded once"
    );
    assert_eq!(
        count(&summary, "only_a_attribute") + count(&summary, "only_a_name"),
        only_a,
        "the split covers the class"
    );
    for class in CLASSES {
        assert!(compare_out.join(format!("{class}.tsv")).is_file(), "{class}.tsv");
    }
}
