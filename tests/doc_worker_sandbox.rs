#![cfg(all(feature = "documents", feature = "intelligence"))]
//! The extraction worker's sandbox (issue #722): a worker that is made to attempt a forbidden action
//! is denied by the platform and goes on to extract, where the same worker without a sandbox
//! succeeds in the forbidden action and aborts (`doc_worker_sandbox_off.rs`).
//!
//! Own test binary: the fault variable is process-wide and the worker pool is built once.
//! Linux needs a kernel with seccomp (every supported one); the filesystem probe runs on macOS only,
//! where Seatbelt is always available, because Landlock depends on the kernel's configuration (the
//! unit tests in `doc_sandbox_linux.rs` cover it and skip where it is missing).

#![cfg(all(feature = "documents", any(target_os = "linux", target_os = "macos")))]

use std::fs;
use std::sync::Once;

use basemind::config::engine::{DocIsolation, DocSandbox};
use basemind::extract::doc::{DocConfig, extract_doc};
use basemind::extract::doc_worker::TEST_FAULT_ENV;

fn sandboxed() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        basemind::store::init_isolated_cache();
        basemind::config::engine::update(|engine| {
            engine.doc_isolation.mode = DocIsolation::Process;
            engine.doc_isolation.workers = 1;
            engine.doc_isolation.sandbox = DocSandbox::Auto;
            engine.doc_isolation.program = Some(env!("CARGO_BIN_EXE_basemind").into());
        });
        // SAFETY: every test of this binary calls `sandboxed` first and this runs once, before any
        // of them reads the environment; the workers inherit it when they are spawned afterwards.
        unsafe { std::env::set_var(TEST_FAULT_ENV, "net.md:probe_socket,write.md:probe_write") };
    });
}

fn config() -> DocConfig {
    DocConfig {
        embed: false,
        embedding_preset: None,
        isolation: DocIsolation::Process,
        ..DocConfig::default()
    }
}

fn extract_probe(name: &str) -> String {
    sandboxed();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, "# Probe\n\nThe worker is sandboxed while it reads this.\n").unwrap();
    let doc = extract_doc(&path, Some("text/markdown"), &config())
        .unwrap_or_else(|error| panic!("the sandbox must deny the probe and the worker must extract: {error:?}"));
    doc.content
}

#[test]
fn a_sandboxed_worker_cannot_open_a_listening_socket_and_still_extracts() {
    assert!(extract_probe("net.md").contains("sandboxed while it reads"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_sandboxed_worker_cannot_write_outside_its_scratch_directory_and_still_extracts() {
    assert!(extract_probe("write.md").contains("sandboxed while it reads"));
}

#[test]
fn a_sandboxed_worker_reads_a_document_from_a_directory_it_was_never_granted() {
    sandboxed();
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("deep").join("nested");
    fs::create_dir_all(&nested).unwrap();
    let path = nested.join("plain.txt");
    fs::write(&path, "Staged into the scratch directory.\n").unwrap();
    let doc = extract_doc(&path, Some("text/plain"), &config()).expect("a staged document extracts");
    assert!(doc.content.contains("Staged into the scratch directory."));
}
