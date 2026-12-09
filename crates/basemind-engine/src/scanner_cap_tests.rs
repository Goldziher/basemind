//! The scan-time workspace byte cap (issue #562, ADR-0061).

use crate::config::ConfigV1;
use crate::scanner::{EmbedMode, NullObserver, ScanReport, ScanSource, scan_with_observer_capped_with_sink};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache, read_status_sidecar};
use crate::store_gc_workspace_cap::{WorkspaceCaps, workspace_usage};

const FILES: usize = 40;

/// A workspace of `FILES` small Rust files, indexed by nothing yet.
fn workspace() -> (tempfile::TempDir, Store) {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..FILES {
        std::fs::write(
            dir.path().join(format!("f{i}.rs")),
            format!("pub fn f{i}() -> u32 {{ {i} }}\npub struct S{i} {{ x: u32 }}\n"),
        )
        .expect("write");
    }
    let store = Store::open(dir.path(), VIEW_WORKING).expect("store");
    (dir, store)
}

fn scan_with(root: &std::path::Path, store: &mut Store, caps: WorkspaceCaps) -> ScanReport {
    scan_with_observer_capped_with_sink(
        &crate::events::Sink::process_default(),
        root,
        store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        &crate::scanner::ScanCancel::new(),
        &mut NullObserver,
        crate::scan_retrieval::Retrieval::none(),
        caps,
    )
    .expect("scan")
}

fn index_cap(bytes: u64) -> WorkspaceCaps {
    WorkspaceCaps {
        index_bytes: Some(bytes),
        vector_bytes: None,
    }
}

/// A cap a little above what the workspace already holds, so the pass may add a few files before it
/// trips. An empty group index is ~400 KiB on disk before the first row, so a fixed byte count
/// would trip before the first file on some machines.
fn room_for_a_few_files(store: &Store) -> u64 {
    workspace_usage(&store.basemind_dir).expect("usage").index_bytes + 2 * 1024
}

#[test]
fn a_byte_cap_below_the_fixture_ends_the_scan_partial_naming_the_cap() {
    let (dir, mut store) = workspace();
    let cap = room_for_a_few_files(&store);
    let report = scan_with(dir.path(), &mut store, index_cap(cap));

    assert!(report.cap_hit, "{report:?}");
    assert!(!report.cancelled, "a cap stop is not a caller cancel");
    assert!(report.stats.updated > 0, "some files must land before the cap trips");
    assert!(report.stats.updated < FILES, "the fixture must not fit the cap");

    let sidecar = read_status_sidecar(&store.basemind_dir).expect("the scan wrote its status");
    assert!(sidecar.partial);
    let summary = sidecar.degraded_summary().expect("a partial scan is degraded");
    assert!(summary.contains("workspace index cap"), "{summary}");
    assert!(
        summary.contains(&cap.to_string()),
        "the reason names the cap: {summary}"
    );
}

#[test]
fn a_raised_byte_cap_completes_without_re_extracting_the_files_the_cut_kept() {
    let (dir, mut store) = workspace();
    let cut_cap = room_for_a_few_files(&store);
    let cut = scan_with(dir.path(), &mut store, index_cap(cut_cap));
    assert!(cut.cap_hit);
    let indexed_by_the_cut = cut.stats.updated;

    // Headroom over what the cut left on disk: a preallocated journal counts at its full length on
    // Windows, so a fixed cap could already be below the usage.
    let raised = room_for_a_few_files(&store) + 64 * 1024 * 1024;
    let full = scan_with(dir.path(), &mut store, index_cap(raised));
    assert!(!full.cap_hit, "{full:?}");
    assert_eq!(
        full.stats.skipped_unchanged, indexed_by_the_cut,
        "the files the cut indexed are reused, not re-extracted"
    );
    assert_eq!(
        full.stats.updated,
        FILES - indexed_by_the_cut,
        "only the files the cut left out are extracted"
    );
    assert_eq!(
        store.index.files.len(),
        FILES,
        "the raised-cap pass covers the workspace"
    );
}

#[test]
fn a_workspace_never_grows_past_its_byte_cap_by_more_than_the_files_in_flight() {
    let (dir, mut store) = workspace();
    let cap = room_for_a_few_files(&store);
    let report = scan_with(dir.path(), &mut store, index_cap(cap));
    assert!(report.cap_hit);

    // The cap is checked before a worker claims a file, so at most the files already in flight
    // finish; the rest of the chunk is never started. The overshoot is those files' rows, not the
    // corpus and not a whole flush batch per worker.
    // Overlapped chunks run side by side, so a loaded machine has up to two chunks of the pool's
    // workers in flight when the cap flips.
    let workers = rayon::current_num_threads();
    assert!(
        report.stats.updated <= 2 * workers + 1,
        "{} files were indexed for a cap that had room for about one, with {workers} workers",
        report.stats.updated
    );
    let usage = workspace_usage(&store.basemind_dir).expect("usage");
    assert!(usage.index_bytes > 0, "the pass wrote something");
    assert!(
        usage.index_bytes <= cap + 512 * 1024,
        "index grew to {} bytes for a {cap}-byte cap, beyond the in-flight files",
        usage.index_bytes
    );
}

#[test]
fn a_file_staged_after_the_cap_flips_is_charged_not_silently_dropped() {
    let (dir, store) = workspace();
    let base = workspace_usage(&store.basemind_dir).expect("usage").index_bytes;
    let cap = crate::scanner_cap::ScanCap::with_caps(&store.basemind_dir, index_cap(base + 1)).expect("cap");
    assert!(!cap.is_hit(), "nothing is charged yet");

    cap.charge_index(10);
    assert!(cap.is_hit(), "the first file's rows pass the one byte of room");
    let after_flip = cap.charged_index_bytes();
    assert!(
        after_flip >= 10,
        "the file whose boundary flipped the cap is charged in full"
    );

    // A worker already staging another file when the cap flips still commits it; its bytes are
    // charged too, so the ledger never undercounts what reached the index.
    cap.charge_index(20);
    assert_eq!(cap.charged_index_bytes(), after_flip + 20);
    let _ = (dir, store);
}

/// A workspace whose files import one another, so the resolve pass has rows to write after the
/// drive has finished.
fn linked_workspace() -> (tempfile::TempDir, Store) {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..FILES {
        let next = (i + 1) % FILES;
        std::fs::write(
            dir.path().join(format!("m{i}.rs")),
            format!(
                "use crate::m{next} as next;\npub fn f{i}() -> u32 {{ next::f{next}() + {i} }}\n\
                 pub struct S{i} {{ x: u32 }}\n"
            ),
        )
        .expect("write");
    }
    let store = Store::open(dir.path(), VIEW_WORKING).expect("store");
    (dir, store)
}

/// Writes `pad_bytes` into the workspace's index tree once the drive has reported its last file:
/// growth the per-file ledger never charged, landing before the resolve pass's re-measure the way
/// the resolve pass's own rows do.
struct PadAfterDrive {
    seen: usize,
    total: usize,
    pad_path: std::path::PathBuf,
    pad_bytes: usize,
}

impl crate::scanner::ScanObserver for PadAfterDrive {
    fn on_file(&mut self, _result: crate::scanner::FileResult) {
        self.seen += 1;
        if self.seen == self.total {
            std::fs::write(&self.pad_path, vec![0u8; self.pad_bytes]).expect("pad write");
        }
    }
}

// Windows has no sparse-aware size here: `on_disk_size` counts the journal fjall preallocates at its
// apparent length, so the measured growth is not the resident charge this test places its cap by.
#[cfg_attr(
    windows,
    ignore = "on_disk_size counts preallocated journals at their apparent length on Windows"
)]
#[test]
fn a_resolve_pass_that_takes_the_index_over_the_cap_ends_the_scan_partial() {
    // The uncapped run says what the two phases write together.
    let (full_dir, mut full_store) = linked_workspace();
    let base_full = workspace_usage(&full_store.basemind_dir).expect("usage").index_bytes;
    let full = scan_with(full_dir.path(), &mut full_store, WorkspaceCaps::NONE);
    assert_eq!(full.stats.updated, FILES);
    let growth = workspace_usage(&full_store.basemind_dir).expect("usage").index_bytes - base_full;
    assert!(growth > 1, "the fixture must write index bytes to bound");

    // The per-file ledger charges resident bytes, which can differ from the bytes the files take
    // on disk, so a cap placed at the disk total could trip inside the drive. Place the cap at
    // twice the growth, where the drive always fits, and write uncharged bytes after the drive
    // that carry the index well past it, as the resolve pass's rows do.
    let (dir, mut store) = linked_workspace();
    let base = workspace_usage(&store.basemind_dir).expect("usage").index_bytes;
    let growth_bytes = usize::try_from(growth).expect("growth fits usize");
    let mut observer = PadAfterDrive {
        seen: 0,
        total: FILES,
        pad_path: store.basemind_dir.join(crate::store::VIEWS_DIR).join("uncharged.pad"),
        pad_bytes: 4 * growth_bytes,
    };
    let report = scan_with_observer_capped_with_sink(
        &crate::events::Sink::process_default(),
        dir.path(),
        &mut store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        &crate::scanner::ScanCancel::new(),
        &mut observer,
        crate::scan_retrieval::Retrieval::none(),
        index_cap(base + 2 * growth),
    )
    .expect("scan");
    assert_eq!(report.stats.updated, FILES, "the drive itself fit under the cap");
    assert!(
        report.cap_hit,
        "the bytes written after the drive took the index over: {report:?}"
    );

    let sidecar = read_status_sidecar(&store.basemind_dir).expect("status sidecar");
    assert!(sidecar.partial, "the pass is recorded partial");
    assert_eq!(sidecar.progress_done, Some(FILES));
    assert_eq!(sidecar.progress_total, Some(FILES));
}

#[test]
fn a_second_pass_at_the_same_cap_keeps_the_coverage_the_first_reached() {
    let (dir, mut store) = workspace();
    let cap = room_for_a_few_files(&store);
    let first = scan_with(dir.path(), &mut store, index_cap(cap));
    assert!(first.cap_hit);
    let first_done = read_status_sidecar(&store.basemind_dir)
        .expect("status sidecar")
        .progress_done
        .expect("a partial scan records its coverage");
    assert!(first_done > 0, "the first pass indexed some files");

    let second = scan_with(dir.path(), &mut store, index_cap(cap));
    assert!(second.cap_hit);
    let sidecar = read_status_sidecar(&store.basemind_dir).expect("status sidecar");
    // Where the cache keeps preallocated files (a Windows journal counts at its full length), the
    // measured usage can shrink between passes and the second pass may still add files; either way
    // the coverage is the first pass's plus whatever this one indexed, never less.
    let held = first_done + second.stats.updated;
    assert_eq!(
        sidecar.progress_done,
        Some(held),
        "a pass must not overwrite the coverage the index already holds"
    );
    assert_eq!(sidecar.progress_total, Some(FILES));
    let summary = sidecar.degraded_summary().expect("still partial");
    assert!(summary.contains(&format!("{held}/{FILES}")), "{summary}");
}

#[test]
fn an_exceeded_vector_cap_declines_the_vectors_without_cutting_the_code_map() {
    let (dir, mut store) = workspace();
    std::fs::create_dir_all(store.basemind_dir.join("lance")).expect("lance dir");
    std::fs::write(store.basemind_dir.join("lance").join("row.bin"), b"xx").expect("row");

    let report = scan_with(
        dir.path(),
        &mut store,
        WorkspaceCaps {
            index_bytes: None,
            vector_bytes: Some(1),
        },
    );
    assert!(!report.cap_hit, "a vector cap is not an index cap");
    assert!(
        report.resolve_mode.is_some(),
        "the resolve pass still runs under an exceeded vector cap"
    );
    assert_eq!(store.index.files.len(), FILES, "the code map is whole");
    let sidecar = read_status_sidecar(&store.basemind_dir).expect("status sidecar");
    assert!(!sidecar.partial, "a vector cap never records a partial code map");
}

#[test]
fn the_cap_remeasures_after_a_write_outside_the_per_file_ledger() {
    let (_dir, store) = workspace();
    let base = workspace_usage(&store.basemind_dir).expect("usage").index_bytes;
    let cap = crate::scanner_cap::ScanCap::with_caps(&store.basemind_dir, index_cap(base + 4096)).expect("cap");
    assert!(!cap.is_hit());

    std::fs::create_dir_all(store.basemind_dir.join("views")).expect("views dir");
    std::fs::write(store.basemind_dir.join("views").join("index.msgpack"), vec![0u8; 8192]).expect("map");
    assert!(
        cap.remeasure(),
        "the code-map rewrite is index growth the per-file ledger never saw"
    );
}

#[test]
fn without_a_byte_cap_the_scan_indexes_everything_and_cache_stats_report_no_caps() {
    let (dir, mut store) = workspace();
    let report = scan_with(dir.path(), &mut store, WorkspaceCaps::NONE);

    assert!(!report.cap_hit);
    assert_eq!(report.stats.updated, FILES);
    assert_eq!(store.index.files.len(), FILES);

    let stats = crate::store_cache_admin::cache_stats(&crate::data_root::DataRoot::current(), &store.basemind_dir)
        .expect("cache stats");
    assert_eq!(stats.workspace_caps, None, "no cap, so the report is unchanged");
    assert!(stats.views_bytes + stats.group_index_bytes > 0);
}

#[test]
fn a_cut_short_index_answers_with_the_partial_byte_cap_notice() {
    let (dir, mut store) = workspace();
    let cap = room_for_a_few_files(&store);
    assert!(scan_with(dir.path(), &mut store, index_cap(cap)).cap_hit);

    let sidecar = read_status_sidecar(&store.basemind_dir).expect("status sidecar");
    let notice = crate::engine::types::LifecycleNotice::for_scan_status(Some(&sidecar))
        .expect("a cut-short index carries the partial notice on every read");
    assert_eq!(notice.state, "index_rebuilding");
    assert!(
        notice.retry,
        "the caller must retry once the index covers the workspace"
    );
}

#[test]
fn a_byte_cap_charges_index_bytes_and_never_trips_without_one() {
    let (dir, mut store) = workspace();
    let base = room_for_a_few_files(&store);
    let cap = crate::scanner_cap::ScanCap::with_caps(&store.basemind_dir, index_cap(base)).expect("a cap");
    assert!(!cap.is_hit());
    cap.charge_index(1024);
    assert_eq!(cap.charged_index_bytes(), 1024);
    assert!(!cap.is_hit(), "1024 of the 2048 bytes of room is within the cap");
    cap.charge_index(2048);
    assert!(cap.is_hit(), "the charged bytes pass the room left under the cap");
    assert!(
        cap.reason()
            .is_some_and(|reason| reason.contains("workspace index cap"))
    );

    assert!(
        crate::scanner_cap::ScanCap::with_caps(&store.basemind_dir, WorkspaceCaps::NONE).is_none(),
        "no cap means no ledger, no measurement and no per-file cost"
    );
    let _ = (dir, &mut store);
}
