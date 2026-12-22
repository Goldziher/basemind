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
        by_cause: BTreeMap::new(),
        examples: examples
            .iter()
            .map(|(path, reason)| DegradedFile {
                path: RelPath::from(*path),
                reason: (*reason).to_string(),
                cause: None,
                detail: None,
            })
            .collect(),
        component: None,
    }
}

#[test]
fn a_component_fallback_is_the_whole_note_when_no_file_degraded() {
    let degraded = DegradedResolution::component("component `resolver-python` is unavailable");
    assert_eq!(degraded.note(), "component `resolver-python` is unavailable");
}

#[test]
fn a_component_fallback_precedes_the_per_file_counts() {
    let mut degraded = summary(1, &[("node_cap", 1)], &[("a.py", "node_cap")]);
    degraded.component = Some("fell back from `resolver-python`".to_owned());
    assert_eq!(
        degraded.note(),
        "fell back from `resolver-python`; resolution degraded for 1 file: node_cap 1 (first: a.py (node_cap))"
    );
}

#[test]
fn merging_a_component_keeps_the_file_counts_and_adds_the_reason() {
    let summary = summary(1, &[("node_cap", 1)], &[("a.py", "node_cap")]);
    let merged = merge_component(Some(summary.clone()), Some("fell back".to_owned())).expect("a summary");
    assert_eq!(merged.files, 1);
    assert_eq!(merged.component.as_deref(), Some("fell back"));
}

#[test]
fn merging_a_component_into_none_yields_a_component_only_summary() {
    let merged = merge_component(None, Some("fell back".to_owned())).expect("a summary");
    assert_eq!(merged.files, 0);
    assert_eq!(merged.note(), "fell back");
    assert!(merge_component(None, None).is_none());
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

#[test]
fn a_recorded_cause_is_counted_and_named_on_its_example() {
    let files = vec![
        (RelPath::from("a.py"), "node_cap:step_cap".to_string()),
        (RelPath::from("b.py"), "error:syntax_error".to_string()),
        (RelPath::from("c.py"), "node_cap:step_cap".to_string()),
        (RelPath::from("d.py"), "timeout".to_string()),
    ];
    let degraded = DegradedResolution::from_files(files).expect("summary");
    assert_eq!(
        degraded.by_reason,
        BTreeMap::from([
            ("error".to_string(), 1),
            ("node_cap".to_string(), 2),
            ("timeout".to_string(), 1)
        ])
    );
    assert_eq!(
        degraded.by_cause,
        BTreeMap::from([("step_cap".to_string(), 2), ("syntax_error".to_string(), 1)])
    );
    assert_eq!(degraded.examples[0].cause.as_deref(), Some("step_cap"));
    assert!(
        degraded.note().contains("a.py (node_cap: step_cap)"),
        "{}",
        degraded.note()
    );
    assert!(degraded.note().contains("syntax_error 1"), "{}", degraded.note());
}

#[test]
fn a_recorded_detail_is_shown_on_its_example_and_an_older_record_still_reads() {
    let files = vec![
        (
            RelPath::from("a.cs"),
            "node_cap:stitch_cap\nbuild: steps=10 phases=10243 paths=7 elapsed_ms=40".to_string(),
        ),
        (RelPath::from("b.cs"), "node_cap:step_cap".to_string()),
    ];
    let degraded = DegradedResolution::from_files(files).expect("summary");
    assert_eq!(
        degraded.examples[0].detail.as_deref(),
        Some("build: steps=10 phases=10243 paths=7 elapsed_ms=40")
    );
    assert_eq!(degraded.examples[1].detail, None);
    assert_eq!(
        degraded.by_cause,
        BTreeMap::from([("step_cap".to_string(), 1), ("stitch_cap".to_string(), 1)])
    );
    assert!(
        degraded
            .note()
            .contains("a.cs (node_cap: stitch_cap; build: steps=10 phases=10243 paths=7 elapsed_ms=40)"),
        "{}",
        degraded.note()
    );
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

/// A scoped pass updates the reasons of the paths it touched only: the untouched file's reason is
/// carried from the recorded map, not re-read. The witness is the deleted resolution blob — a full
/// sweep could not report a file whose facts it cannot open.
#[cfg(feature = "code-intel-stack")]
#[test]
fn a_scoped_pass_reads_only_the_paths_it_touched() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    // Resolution blobs are content-addressed in a process-wide namespace, and this test deletes
    // one: a fixture no other test writes keeps that deletion private.
    let unique = |tag: &str| format!("{}# {tag}: unique to the scoped-pass test\n", over_cap_python());
    std::fs::write(dir.path().join("big.py"), unique("big")).expect("big.py");
    std::fs::write(dir.path().join("small.py"), "def small():\n    return 1\n").expect("small.py");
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
    assert_eq!(
        report.resolution_degraded.expect("node_cap recorded").files,
        1,
        "the over-cap file degraded"
    );

    // The untouched file's facts are gone; only the recorded map can still name it.
    let big = RelPath::from("big.py");
    let hash = store.index.files.get(&big).expect("big.py indexed").hash_hex.clone();
    std::fs::remove_file(store.blob_path_rref_hex(&hash)).expect("drop the untouched facts");

    std::fs::write(dir.path().join("small.py"), "def small():\n    return 2\n").expect("edit");
    let changed = crate::scanner::scan_named_paths_with_observer(
        dir.path(),
        &mut store,
        &crate::config::Config::with_defaults(),
        &[dir.path().join("small.py")],
        crate::scanner::EmbedMode::Deferred,
        &crate::scanner::ScanCancel::default(),
        &mut crate::scanner::NullObserver,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a changed named rescan");

    let degraded = changed.resolution_degraded.expect("the carried reason");
    assert_eq!(degraded.files, 1);
    assert_eq!(degraded.examples[0].path, big);
    assert_eq!(degraded.by_reason.get("node_cap"), Some(&1));

    // A touched path that starts degrading is recorded, and a removed one is dropped.
    std::fs::write(dir.path().join("also.py"), unique("also")).expect("also.py");
    crate::scanner::scan_named_paths_with_observer(
        dir.path(),
        &mut store,
        &crate::config::Config::with_defaults(),
        &[dir.path().join("also.py")],
        crate::scanner::EmbedMode::Deferred,
        &crate::scanner::ScanCancel::default(),
        &mut crate::scanner::NullObserver,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a rescan of a new over-cap file");
    let both = crate::intel::degraded::from_store(&store).expect("two degraded files");
    assert_eq!(both.files, 2, "{both:?}");

    std::fs::remove_file(dir.path().join("big.py")).expect("remove big.py");
    crate::scanner::scan_named_paths_with_observer(
        dir.path(),
        &mut store,
        &crate::config::Config::with_defaults(),
        &[dir.path().join("big.py")],
        crate::scanner::EmbedMode::Deferred,
        &crate::scanner::ScanCancel::default(),
        &mut crate::scanner::NullObserver,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a rescan of a removed file");
    let after = crate::intel::degraded::from_store(&store).expect("one degraded file");
    assert_eq!(after.files, 1, "{after:?}");
    assert_eq!(after.examples[0].path, RelPath::from("also.py"));
}

/// A whole-tree pass over an unchanged tree skips the resolve and keeps the recorded reasons: it
/// must not reopen every file's resolution blob to re-derive them.
#[cfg(feature = "code-intel-stack")]
#[test]
fn an_unchanged_whole_tree_pass_keeps_the_recorded_reasons_without_reading_the_blobs() {
    let (dir, mut store, first) = scan_over_cap_python();
    assert_eq!(first.resolution_degraded.expect("node_cap recorded").files, 1);

    // Only the recorded map can still name the file: a sweep that reopened the blob would find none.
    let hash = store
        .index
        .files
        .get(&RelPath::from("big.py"))
        .expect("big.py indexed")
        .hash_hex
        .clone();
    std::fs::remove_file(store.blob_path_rref_hex(&hash)).expect("drop the facts");

    let again = crate::scanner::scan(
        dir.path(),
        &mut store,
        &crate::config::Config::with_defaults(),
        crate::scanner::ScanSource::WorkingTree,
        crate::scanner::EmbedMode::Inline,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("second scan");
    assert_eq!(
        again.resolve_mode,
        Some(crate::intel::resolve_state::ResolveMode::Skipped),
        "nothing moved, so the resolve did not run"
    );
    let degraded = again.resolution_degraded.expect("the recorded reason is carried");
    assert_eq!(degraded.files, 1);
    assert_eq!(degraded.examples[0].path, RelPath::from("big.py"));
}

/// A forced named pass re-resolves a file whose content never changed — the refresh a component
/// install owes, where a plain named pass of an unchanged file ends before the resolve lane and the
/// facts stay those the fallback engine cached.
#[cfg(feature = "code-intel-stack")]
#[test]
fn a_forced_named_pass_re_resolves_an_unchanged_file() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    // Blobs are content-addressed in one cache shared by every test of the process: the shared
    // over-cap body would let a concurrent test write the very blob this one proves absent. A
    // comment only this test carries gives the file a hash no other test produces.
    let body = format!(
        "# {}\n{}",
        "a_forced_named_pass_re_resolves_an_unchanged_file",
        over_cap_python()
    );
    std::fs::write(dir.path().join("big.py"), body).expect("big.py");
    let config = crate::config::Config::with_defaults();
    let mut store = crate::store::Store::open(dir.path(), crate::store::VIEW_WORKING).expect("store");
    crate::scanner::scan(
        dir.path(),
        &mut store,
        &config,
        crate::scanner::ScanSource::WorkingTree,
        crate::scanner::EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");
    let big = RelPath::from("big.py");
    let hash = store.index.files.get(&big).expect("big.py indexed").hash_hex.clone();
    let named = [dir.path().join("big.py")];
    // The witness: only a pass that truly ran the resolve lane can bring the facts back.
    std::fs::remove_file(store.blob_path_rref_hex(&hash)).expect("drop the cached facts");

    let plain = crate::scanner::scan_paths_with_observer(
        dir.path(),
        &mut store,
        &config,
        &named,
        crate::scanner::EmbedMode::Deferred,
        &crate::scanner::ScanCancel::default(),
        &mut crate::scanner::NullObserver,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a named pass of an unchanged file");
    assert!(
        plain.resolution_degraded.is_none(),
        "the unchanged shortcut ends the pass"
    );
    assert!(
        !store.blob_path_rref_hex(&hash).exists(),
        "an unchanged named pass recomputed nothing"
    );

    let forced = crate::scanner::scan_paths_forcing_resolve_with_sink(
        &crate::events::Sink::process_default(),
        dir.path(),
        &mut store,
        &config,
        &named,
        crate::scanner::EmbedMode::Deferred,
        &crate::scanner::ScanCancel::default(),
        &mut crate::scanner::NullObserver,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a forced named pass");
    assert!(
        store.blob_path_rref_hex(&hash).exists(),
        "the forced pass recomputed the facts"
    );
    let degraded = forced.resolution_degraded.expect("the forced pass records the summary");
    assert_eq!(degraded.by_reason.get("node_cap"), Some(&1), "{degraded:?}");
    assert_eq!(
        crate::store::read_status_sidecar(&store.basemind_dir).and_then(|sidecar| sidecar.resolution_degraded),
        Some(degraded),
        "the summary reached the status sidecar a status read serves"
    );
}
