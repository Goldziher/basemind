//! The degraded-resolution summary: its note, and the scan that records a `node_cap`.

use std::collections::BTreeMap;

use super::*;

fn summary(files: usize, reasons: &[(&str, usize)], examples: &[(&str, &str)]) -> DegradedResolution {
    DegradedResolution {
        files,
        by_reason: reasons
            .iter()
            .map(|(reason, count)| ((*reason).to_string(), *count))
            .collect::<BTreeMap<_, _>>(),
        examples: examples
            .iter()
            .map(|(path, reason)| DegradedFile {
                path: RelPath::from(*path),
                reason: (*reason).to_string(),
            })
            .collect(),
    }
}

#[test]
fn the_note_names_the_count_each_reason_and_the_first_paths() {
    let degraded = summary(3, &[("node_cap", 2), ("timeout", 1)], &[("a.py", "node_cap")]);
    assert_eq!(
        degraded.note(),
        "resolution degraded for 3 files: node_cap 2, timeout 1 (first: a.py (node_cap))"
    );
    assert_eq!(
        summary(1, &[("timeout", 1)], &[("b.py", "timeout")]).note(),
        "resolution degraded for 1 file: timeout 1 (first: b.py (timeout))"
    );
    assert_eq!(
        summary(2, &[("node_cap", 2)], &[]).note(),
        "resolution degraded for 2 files: node_cap 2"
    );
}

/// The summary is deterministic and bounded: the exact count per reason, and the first three paths
/// in path order however the scan visited them, so two identical indexes answer byte for byte.
#[test]
fn the_examples_are_the_first_paths_in_order_and_the_count_stays_exact() {
    let files = vec![
        (RelPath::from("z.py"), "timeout".to_string()),
        (RelPath::from("m.py"), "node_cap".to_string()),
        (RelPath::from("a.py"), "node_cap".to_string()),
        (RelPath::from("b.py"), "non_utf8".to_string()),
    ];
    let degraded = DegradedResolution::from_files(files).expect("summary");
    assert_eq!(degraded.files, 4, "the count is exact, not the capped list");
    assert_eq!(
        degraded.by_reason,
        BTreeMap::from([
            ("node_cap".to_string(), 2),
            ("non_utf8".to_string(), 1),
            ("timeout".to_string(), 1)
        ])
    );
    let paths: Vec<String> = degraded.examples.iter().map(|file| file.path.to_string()).collect();
    assert_eq!(paths, ["a.py", "b.py", "m.py"], "first three in path order");
    assert_eq!(degraded.examples[0].reason, "node_cap");

    let reversed = vec![
        (RelPath::from("b.py"), "non_utf8".to_string()),
        (RelPath::from("a.py"), "node_cap".to_string()),
        (RelPath::from("m.py"), "node_cap".to_string()),
        (RelPath::from("z.py"), "timeout".to_string()),
    ];
    let again = DegradedResolution::from_files(reversed).expect("summary");
    assert_eq!(
        serde_json::to_string(&degraded).expect("json"),
        serde_json::to_string(&again).expect("json"),
        "visit order never changes the answer"
    );
    assert!(DegradedResolution::from_files(Vec::new()).is_none());
}

#[cfg(feature = "code-intel-stack")]
fn scan_over_cap_python() -> (tempfile::TempDir, crate::store::Store, crate::scanner::ScanReport) {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("big.py"), over_cap_python()).expect("big.py");
    let mut store = crate::store::Store::open(dir.path(), crate::store::VIEW_WORKING).expect("store");
    let report = crate::scanner::scan(
        dir.path(),
        &mut store,
        &crate::config::Config::with_defaults(),
        crate::scanner::ScanSource::WorkingTree,
        crate::scanner::EmbedMode::Inline,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");
    (dir, store, report)
}

/// A repository with no degraded file records no summary, and the sidecar omits the field.
#[cfg(feature = "code-intel-stack")]
#[test]
fn a_healthy_scan_records_no_degraded_resolution() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.py"), "def a():\n    return 1\n").expect("a.py");
    let mut store = crate::store::Store::open(dir.path(), crate::store::VIEW_WORKING).expect("store");
    let report = crate::scanner::scan(
        dir.path(),
        &mut store,
        &crate::config::Config::with_defaults(),
        crate::scanner::ScanSource::WorkingTree,
        crate::scanner::EmbedMode::Inline,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");
    assert_eq!(report.resolution_degraded, None);
    let sidecar = crate::store::read_status_sidecar(&store.basemind_dir).expect("sidecar");
    assert_eq!(sidecar.resolution_degraded, None);
    let json = serde_json::to_value(&sidecar).expect("json");
    assert!(json.get("resolution_degraded").is_none(), "{json}");
}

/// The fixture over the stack-graph node cap reports `node_cap` in the scan report, the sidecar a
/// status read serves, and the summary note the CLI prints.
#[cfg(feature = "code-intel-stack")]
#[test]
fn a_file_over_the_stack_graph_cap_reports_node_cap_in_the_scan_summary() {
    let (_dir, store, report) = scan_over_cap_python();
    let degraded = report.resolution_degraded.expect("node_cap recorded");
    assert_eq!(degraded.files, 1);
    assert_eq!(degraded.by_reason.get("node_cap"), Some(&1));
    assert_eq!(degraded.examples[0].path, RelPath::from("big.py"));
    assert!(degraded.note().contains("node_cap"), "{}", degraded.note());

    let sidecar = crate::store::read_status_sidecar(&store.basemind_dir).expect("sidecar");
    assert_eq!(sidecar.resolution_degraded, Some(degraded));
}
