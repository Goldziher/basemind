//! The `resolver-rust` helper over its real framed transport: the conformance suite, and the session
//! a host runs against a build that links no analyzer.
//!
//! The helper is a workspace of its own (rust-analyzer's salsa cannot share the root lockfile), so
//! `cargo test` here cannot build it. Every test is `#[ignore]`d and reads the binary's path from
//! `BASEMIND_COMPONENT_RESOLVER_RUST_BIN`; CI builds it first and runs `--ignored`. Running them with
//! the variable unset fails with the command that builds it, because a test that quietly spawned
//! nothing would be the vacuous pass these tests exist to prevent.

use std::path::PathBuf;

use basemind_component_conformance::{Identity, Launcher, Session, run_with};
use basemind_component_protocol::{
    Configure, ModuleBatch, ModuleIndex, ModuleItem, PROTOCOL_VERSION, Request, Response,
};

const BIN_ENV: &str = "BASEMIND_COMPONENT_RESOLVER_RUST_BIN";

const ENGINE: &str = "rust-analyzer";

fn launcher() -> Launcher {
    let Some(binary) = std::env::var_os(BIN_ENV) else {
        panic!(
            "{BIN_ENV} is not set; build the helper with `cargo build --manifest-path \
             crates/basemind-component-resolver-rust/Cargo.toml` and point the variable at \
             crates/basemind-component-resolver-rust/target/debug/basemind-component-resolver-rust"
        );
    };
    Launcher::new(PathBuf::from(binary), Identity::new("resolver-rust", "0.0.0"))
}

fn session() -> Session {
    let mut session = launcher().start().expect("the helper starts");
    session.handshake().expect("the handshake answers");
    session
}

#[test]
#[ignore = "needs the resolver-rust binary; set BASEMIND_COMPONENT_RESOLVER_RUST_BIN"]
fn the_suite_passes_against_resolver_rust() {
    let outcomes = run_with(&launcher());
    let failures: Vec<String> = outcomes
        .iter()
        .filter(|outcome| !outcome.ok)
        .map(|outcome| format!("{}: {}", outcome.name, outcome.detail))
        .collect();
    assert!(!outcomes.is_empty(), "the suite ran no case");
    assert!(failures.is_empty(), "resolver-rust fails: {failures:?}");
}

#[test]
#[ignore = "needs the resolver-rust binary; set BASEMIND_COMPONENT_RESOLVER_RUST_BIN"]
fn it_describes_both_capabilities_for_rust() {
    let describe = session().describe_call(1).expect("the helper describes itself");
    assert_eq!(describe.component, "resolver-rust");
    assert_eq!(describe.protocol, PROTOCOL_VERSION);
    let names: Vec<&str> = describe
        .capabilities
        .iter()
        .map(|capability| capability.capability.as_str())
        .collect();
    assert_eq!(names, ["resolve.module", "resolve.file"]);
    assert!(
        describe
            .capabilities
            .iter()
            .all(|capability| capability.languages == ["rust"] && capability.engine == ENGINE)
    );
}

/// A build without the analyzer, or a repository whose workspace cannot load, misses every lookup
/// and says nothing else: the host's built-in resolution answers, and the session stays usable.
#[test]
#[ignore = "needs the resolver-rust binary; set BASEMIND_COMPONENT_RESOLVER_RUST_BIN"]
fn a_lookup_over_a_repository_with_no_workspace_misses_and_the_session_survives() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::write(dir.path().join("a.rs"), "use crate::b::Item;\n").expect("a.rs");
    let mut session = session();
    let toml = format!(
        "root = {:?}\n[code_intel.rust_analyzer]\nenabled = true\nload_timeout_secs = 20\n",
        dir.path().to_str().expect("a utf-8 temp path")
    );
    let configured = session
        .call(
            1,
            &Request::Configure(Configure {
                config_id: 4,
                fingerprint: String::new(),
                toml,
            }),
        )
        .expect("configure answers");
    assert!(matches!(configured, Response::Configured));
    let files = ["a.rs", "b.rs"].map(str::to_owned).to_vec();
    let indexed = session
        .call(2, &Request::Index(ModuleIndex { files }))
        .expect("index answers");
    assert!(matches!(indexed, Response::Indexed));

    let batch = |id| {
        Request::ResolveModule(ModuleBatch {
            config_id: id,
            engine: ENGINE.to_owned(),
            lookups: vec![ModuleItem {
                importer: "a.rs".to_owned(),
                specifier: "crate::b::Item".to_owned(),
                imported: None,
                submodule: false,
                package: None,
            }],
        })
    };
    let Response::Modules(result) = session.call(3, &batch(4)).expect("a lookup answers") else {
        panic!("a module answer");
    };
    assert_eq!(result.targets, [None]);

    // A batch built under another configuration is refused, and the helper keeps serving.
    assert!(session.call(4, &batch(5)).is_err());
    let Response::Modules(again) = session.call(5, &batch(4)).expect("the session survives a refusal") else {
        panic!("a module answer");
    };
    assert_eq!(again.targets, [None]);
}
