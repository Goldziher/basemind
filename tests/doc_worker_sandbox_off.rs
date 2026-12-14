#![cfg(all(feature = "documents", feature = "intelligence"))]
//! The control for `doc_worker_sandbox.rs` (issue #722): with `worker_sandbox = "off"` the same
//! probes succeed in the forbidden action, the worker aborts, and the document fails. It proves the
//! probes in the sandboxed test can fail, so their passing means the sandbox denied them.

#![cfg(all(feature = "documents", any(target_os = "linux", target_os = "macos")))]

use std::fs;

use basemind::config::engine::{DocIsolation, DocSandbox};
use basemind::extract::ExtractError;
use basemind::extract::doc::{DocConfig, extract_doc};
use basemind::extract::doc_worker::TEST_FAULT_ENV;

#[test]
fn without_a_sandbox_the_socket_probe_succeeds_and_aborts_the_worker() {
    basemind::store::init_isolated_cache();
    basemind::config::engine::update(|engine| {
        engine.doc_isolation.mode = DocIsolation::Process;
        engine.doc_isolation.workers = 1;
        engine.doc_isolation.sandbox = DocSandbox::Off;
        engine.doc_isolation.program = Some(env!("CARGO_BIN_EXE_basemind").into());
    });
    // SAFETY: this is the only test of the binary and nothing has read the environment yet; the
    // worker inherits it when it is spawned afterwards.
    unsafe { std::env::set_var(TEST_FAULT_ENV, "net.md:probe_socket") };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("net.md");
    fs::write(&path, "# Probe\n\nNo sandbox here.\n").unwrap();
    let config = DocConfig {
        embed: false,
        embedding_preset: None,
        isolation: DocIsolation::Process,
        ..DocConfig::default()
    };

    let error = extract_doc(&path, Some("text/markdown"), &config).expect_err("the probe escapes and aborts");
    assert!(
        matches!(
            error,
            ExtractError::DocWorker {
                reason: "worker_crashed",
                ..
            }
        ),
        "got {error:?}"
    );
}
