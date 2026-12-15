#![cfg(all(feature = "documents", feature = "intelligence"))]
//! OCR with an operator-supplied tessdata directory and `BASEMIND_OFFLINE=1` (#569).
//!
//! The probe runs in a child process of this test binary, with its environment set by `Command`
//! before it starts, so the scenario is the one an operator gets from the exported variables. The
//! parent points every proxy variable at a loopback listener it owns and records every connection
//! the child makes: with a populated directory OCR must succeed and the listener must stay quiet.
//!
//! The pinned `eng.traineddata` is not committed. The parent obtains it through `models prefetch`
//! (which verifies the pin) or copies `BASEMIND_TEST_TESSDATA`; when neither works the test fails
//! instead of passing without having checked anything. A second probe covers the offline refusal:
//! with an empty directory the scan must fail the document and open no connection.

#![cfg(feature = "documents-ocr")]

use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use basemind::config::ConfigV1;
use basemind::extract::doc::DocBlobs;
use basemind::scanner::{CollectObserver, EmbedMode, FileStatus, ScanCancel, ScanSource, scan_with_observer};
use basemind::store::Store;

/// A populated tessdata directory, or `None` with the reason already printed.
fn populated_tessdata() -> Option<(tempfile::TempDir, PathBuf)> {
    let dir = tempfile::tempdir().ok()?;
    let tessdata = dir.path().join("tessdata");
    if let Some(source) = std::env::var_os("BASEMIND_TEST_TESSDATA") {
        std::fs::create_dir_all(&tessdata).ok()?;
        std::fs::copy(source, tessdata.join("eng.traineddata")).ok()?;
    }

    let mut config = basemind::engine::EngineConfig::default();
    config.data_root = basemind::data_root::DataRoot::new(dir.path().join("data"));
    config.ocr.tessdata_dir = Some(tessdata.clone());
    if let Err(error) = basemind::engine::Engine::new(config) {
        panic!("the test engine must install (set BASEMIND_TEST_TESSDATA when offline): {error}");
    }
    let selection = basemind::models::Selection {
        ocr: vec!["eng".to_string()],
        ..Default::default()
    };
    if let Err(error) = basemind::models::prefetch(&selection, |_| {}) {
        panic!("the pinned eng.traineddata must be available (set BASEMIND_TEST_TESSDATA to a local copy): {error}");
    }
    let mut fetched: Vec<_> = std::fs::read_dir(&tessdata)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    fetched.sort();
    assert_eq!(
        fetched,
        [std::ffi::OsString::from("eng.traineddata")],
        "prefetch must download only the pinned file into an empty directory"
    );
    Some((dir, tessdata))
}

/// Every proxy variable the child might read, pointed at `proxy`.
fn point_proxies(child: &mut Command, proxy: &str) {
    for name in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        child.env(name, proxy);
    }
    child.env("NO_PROXY", "").env("no_proxy", "");
}

/// Run the child probe in offline mode, recording every proxy connection it opens.
fn run_probe(workspace: &Path, tessdata: &Path, mode: &str) -> (std::process::Output, usize) {
    let data_home = tempfile::tempdir().expect("data home");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the connection recorder");
    listener.set_nonblocking(true).expect("non-blocking listener");
    let proxy = format!("http://{}", listener.local_addr().expect("listener address"));
    let seen = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let recorder = {
        let seen = Arc::clone(&seen);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || record_connections(&listener, &seen, &stop))
    };

    let mut child = Command::new(std::env::current_exe().expect("this test binary"));
    child
        .args(["--exact", "probe", "--ignored", "--nocapture", "--test-threads=1"])
        .env("PROBE_MODE", mode)
        .env("PROBE_WORKSPACE", workspace)
        .env("BASEMIND_TESSDATA_DIR", tessdata)
        .env("BASEMIND_DATA_HOME", data_home.path())
        .env("BASEMIND_OFFLINE", "1")
        .env("HF_HUB_OFFLINE", "1")
        .env_remove("BASEMIND_MODEL_CACHE_DIR")
        .env_remove("BASEMIND_TOKENIZER_CACHE_DIR");
    point_proxies(&mut child, &proxy);
    let output = child.output().expect("run the OCR probe");

    stop.store(true, Ordering::SeqCst);
    recorder.join().expect("stop the connection recorder");
    (output, seen.load(Ordering::SeqCst))
}

/// The scanned workspace with the OCR fixture image in it.
fn workspace_with_image() -> tempfile::TempDir {
    let workspace = tempfile::tempdir().expect("workspace");
    let image = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/media/basemind-social.png");
    std::fs::copy(&image, workspace.path().join("basemind-social.png")).expect("copy the OCR fixture");
    workspace
}

#[test]
fn ocr_runs_without_a_connection_when_tessdata_is_supplied() {
    let (_data, tessdata) = populated_tessdata().expect("a populated tessdata directory");
    let workspace = workspace_with_image();
    let (output, connections) = run_probe(workspace.path(), &tessdata, "ocr");
    assert!(
        output.status.success(),
        "the offline OCR probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        connections, 0,
        "OCR with a populated tessdata directory opened a connection (a proxy is a download attempt)"
    );
}

#[test]
fn ocr_refuses_the_network_for_a_missing_trained_data_in_offline_mode() {
    let empty = tempfile::tempdir().expect("empty tessdata");
    let tessdata = empty.path().join("tessdata");
    std::fs::create_dir_all(&tessdata).expect("create the empty directory");
    let workspace = workspace_with_image();
    let (output, connections) = run_probe(workspace.path(), &tessdata, "offline");
    assert!(
        output.status.success(),
        "the offline refusal probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        connections, 0,
        "offline mode must refuse a missing trained-data file without opening a connection"
    );
    assert_eq!(
        std::fs::read_dir(&tessdata).expect("read the directory").count(),
        0,
        "offline mode must not write anything into the tessdata directory"
    );
}

/// Accept connections until stopped and count them. A proxy connection is what a download would
/// open first, so a count above zero means the child tried to reach the network.
fn record_connections(listener: &TcpListener, seen: &AtomicUsize, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                seen.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break,
        }
    }
    // Drain anything queued just before the loop stopped.
    while let Ok((stream, _)) = listener.accept() {
        seen.fetch_add(1, Ordering::SeqCst);
        drop(stream);
    }
}

fn scan_collecting(root: &Path, cfg: &ConfigV1) -> (basemind::scanner::ScanReport, CollectObserver) {
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).expect("open store");
    let mut observer = CollectObserver::new();
    let report = scan_with_observer(
        root,
        &mut store,
        cfg,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        &ScanCancel::new(),
        &mut observer,
        basemind::retrieval_wiring::backend(),
    )
    .expect("scan");
    (report, observer)
}

/// The body of the child process; ignored so the suite never runs it directly.
#[test]
#[ignore = "run by ocr_runs_without_a_connection_when_tessdata_is_supplied"]
fn probe() {
    let mode = std::env::var("PROBE_MODE").unwrap_or_default();
    if mode != "ocr" && mode != "offline" {
        return;
    }
    let root = PathBuf::from(std::env::var("PROBE_WORKSPACE").expect("PROBE_WORKSPACE is set"));
    basemind::cli::env_config::install_from_env().expect("install the engine from the environment");
    assert_eq!(
        std::env::var("BASEMIND_OFFLINE").as_deref(),
        Ok("1"),
        "the parent must run the probe in offline mode"
    );

    let mut cfg = ConfigV1::with_defaults();
    cfg.documents.enabled = true;
    cfg.documents.embed = false;
    cfg.documents.ocr.enabled = true;
    let (report, observer) = scan_collecting(&root, &cfg);

    if mode == "offline" {
        // A missing trained-data file disables OCR but leaves the rest of the document tier alone:
        // the image is still indexed, without the text OCR would have produced, and nothing is
        // downloaded.
        assert_eq!(
            report.stats.docs_indexed, 1,
            "the document tier must still index the image without OCR: {:?}",
            report.stats
        );
        assert_eq!(
            report.stats.extract_failed, 0,
            "a missing trained-data file must not fail the document: {:?}",
            report.stats
        );
        let chunk_count = observer
            .results()
            .iter()
            .find_map(|result| match &result.status {
                FileStatus::DocIndexed { chunk_count, .. } if result.path == "basemind-social.png" => {
                    Some(*chunk_count)
                }
                _ => None,
            })
            .expect("the image is reported as an indexed document");
        assert_eq!(chunk_count, 0, "an image with no OCR text has nothing to chunk");
        let store = Store::open(&root, basemind::store::VIEW_WORKING).expect("open store");
        let hash_hex = store
            .lookup_doc("basemind-social.png")
            .expect("the image is tracked")
            .hash_hex
            .clone();
        let doc = store
            .read_doc_by_hex(&hash_hex)
            .expect("read doc blob")
            .expect("doc blob");
        assert!(
            !doc.content.to_lowercase().contains("basemind"),
            "offline mode must not OCR without a trained-data file: {:?}",
            doc.content
        );
        return;
    }
    assert_eq!(report.stats.docs_indexed, 1, "stats: {:?}", report.stats);
    assert_eq!(report.stats.extract_failed, 0, "stats: {:?}", report.stats);
    let chunk_count = observer
        .results()
        .iter()
        .find_map(|result| match &result.status {
            FileStatus::DocIndexed { chunk_count, .. } if result.path == "basemind-social.png" => Some(*chunk_count),
            _ => None,
        })
        .expect("the image is reported as an indexed document");
    assert!(chunk_count > 0, "OCR must yield text to chunk");

    let store = Store::open(&root, basemind::store::VIEW_WORKING).expect("open store");
    let hash_hex = store
        .lookup_doc("basemind-social.png")
        .expect("the image is tracked")
        .hash_hex
        .clone();
    let doc = store
        .read_doc_by_hex(&hash_hex)
        .expect("read doc blob")
        .expect("doc blob");
    assert!(
        doc.content.to_lowercase().contains("basemind"),
        "OCR text does not contain the fixture's word: {:?}",
        doc.content
    );
}
