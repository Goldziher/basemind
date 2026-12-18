//! The component over the protocol methods: describe, configure, index and resolve.

use std::path::Path;

use basemind_component_protocol::{
    BasemindComponent, BatchFile, Configure, FileOutcome, ModuleBatch, ModuleIndex, ModuleItem, PROTOCOL_VERSION,
    Request, ResolveBatch, Response, TokenizeBatch, decode_describe, decode_response, encode_request,
};
use tempfile::TempDir;

use super::{ENGINE, ENGINE_VERSION, RustComponent};
use crate::analyzer::{Analyzer, AnalyzerError, DefinitionSpan, Loader, Unavailable};
use crate::settings::Settings;

/// An engine that resolves every path to `b.rs`.
struct AlwaysB;

struct AlwaysBAnalyzer;

impl Analyzer for AlwaysBAnalyzer {
    fn definition_file(&mut self, _importer: &str, _offset: usize) -> Result<Option<String>, AnalyzerError> {
        Ok(Some("b.rs".to_owned()))
    }

    fn definition_span(&mut self, file: &str, _offset: usize) -> Result<Option<DefinitionSpan>, AnalyzerError> {
        Ok(Some(DefinitionSpan {
            file: file.to_owned(),
            start: 0,
            end: 2,
        }))
    }
}

impl Loader for AlwaysB {
    fn load(&self, _root: &Path, _settings: &Settings) -> Result<Box<dyn Analyzer>, AnalyzerError> {
        Ok(Box::new(AlwaysBAnalyzer))
    }
}

fn call<L: Loader>(component: &RustComponent<L>, request: Request) -> Result<Response, String> {
    let header = encode_request(&request).expect("encode request");
    let bytes = component.call(&header, &[]).map_err(|error| error.message)?;
    Ok(decode_response(&bytes).expect("decode response"))
}

fn configure<L: Loader>(component: &RustComponent<L>, config_id: u64, root: &Path, enabled: bool) {
    let toml = format!(
        "root = {:?}\n[code_intel.rust_analyzer]\nenabled = {enabled}\n",
        root.to_str().expect("a utf-8 temp path")
    );
    let request = Request::Configure(Configure {
        config_id,
        fingerprint: String::new(),
        toml,
    });
    assert!(matches!(call(component, request), Ok(Response::Configured)));
}

fn index<L: Loader>(component: &RustComponent<L>) {
    let files = ["a.rs", "b.rs"].map(str::to_owned).to_vec();
    assert!(matches!(
        call(component, Request::Index(ModuleIndex { files })),
        Ok(Response::Indexed)
    ));
}

fn batch(engine: &str, config_id: u64) -> Request {
    Request::ResolveModule(ModuleBatch {
        config_id,
        engine: engine.to_owned(),
        lookups: vec![ModuleItem {
            importer: "a.rs".to_owned(),
            specifier: "crate::b::Item".to_owned(),
            imported: None,
            submodule: false,
            package: None,
        }],
    })
}

fn repo() -> TempDir {
    let dir = TempDir::new().expect("a temp dir");
    std::fs::write(dir.path().join("a.rs"), "use crate::b::Item;\n").expect("a.rs");
    dir
}

fn targets(response: Result<Response, String>) -> Vec<Option<String>> {
    let Ok(Response::Modules(result)) = response else {
        panic!("a module answer, got {response:?}");
    };
    result.targets
}

#[test]
fn should_describe_the_rust_analyzer_module_resolver() {
    let describe = decode_describe(&RustComponent::new(Unavailable).describe().expect("describe")).expect("decode");
    assert_eq!(describe.component, super::COMPONENT);
    assert_eq!(describe.protocol, PROTOCOL_VERSION);
    let names: Vec<&str> = describe
        .capabilities
        .iter()
        .map(|capability| capability.capability.as_str())
        .collect();
    assert_eq!(names, ["resolve.module", "resolve.file"]);
    for capability in &describe.capabilities {
        assert_eq!(capability.languages, ["rust"]);
        assert_eq!(capability.engine, ENGINE);
        assert_eq!(capability.engine_version, ENGINE_VERSION);
    }
}

#[test]
fn should_resolve_through_the_engine_once_configured_and_indexed() {
    let dir = repo();
    let component = RustComponent::new(AlwaysB);
    configure(&component, 7, dir.path(), true);
    index(&component);
    assert_eq!(targets(call(&component, batch(ENGINE, 7))), [Some("b.rs".to_owned())]);
}

#[test]
fn should_miss_everything_while_the_deep_mode_is_off() {
    let dir = repo();
    let component = RustComponent::new(AlwaysB);
    configure(&component, 7, dir.path(), false);
    index(&component);
    assert_eq!(targets(call(&component, batch(ENGINE, 7))), [None]);
}

#[test]
fn should_miss_everything_in_a_build_without_the_analyzer() {
    let dir = repo();
    let component = RustComponent::new(Unavailable);
    configure(&component, 7, dir.path(), true);
    index(&component);
    assert_eq!(targets(call(&component, batch(ENGINE, 7))), [None]);
}

#[test]
fn should_refuse_a_batch_for_another_engine() {
    let component = RustComponent::new(AlwaysB);
    let error = call(&component, batch("ty", 0)).unwrap_err();
    assert!(error.contains("rust-analyzer") && error.contains("`ty`"), "{error}");
}

#[test]
fn should_refuse_a_batch_from_another_configuration() {
    let dir = repo();
    let component = RustComponent::new(AlwaysB);
    configure(&component, 7, dir.path(), true);
    let error = call(&component, batch(ENGINE, 6)).unwrap_err();
    assert!(error.contains("configuration 6") && error.contains("runs 7"), "{error}");
}

#[test]
fn should_refuse_a_malformed_configure_payload() {
    let component = RustComponent::new(AlwaysB);
    let request = Request::Configure(Configure {
        config_id: 1,
        fingerprint: String::new(),
        toml: "[code_intel.rust_analyzer]\nmax_files = 0\n".to_owned(),
    });
    let error = call(&component, request).unwrap_err();
    assert!(error.contains("max_files"), "{error}");
}

fn resolve_request(engine: &str, config_id: u64, source: &[u8]) -> (Request, Vec<u8>) {
    let request = Request::Resolve(ResolveBatch {
        config_id,
        engine: engine.to_owned(),
        threads: 0,
        files: vec![BatchFile {
            path: "a.rs".to_owned(),
            language: "rust".to_owned(),
            digest: String::new(),
            start: 0,
            len: u32::try_from(source.len()).expect("a small source"),
        }],
    });
    (request, source.to_vec())
}

fn call_with_body<L: Loader>(component: &RustComponent<L>, request: &Request, body: &[u8]) -> Result<Response, String> {
    let header = encode_request(request).expect("encode request");
    let bytes = component.call(&header, body).map_err(|error| error.message)?;
    Ok(decode_response(&bytes).expect("decode response"))
}

#[test]
fn should_answer_a_file_batch_with_the_definitions_of_its_identifiers() {
    let dir = repo();
    let component = RustComponent::new(AlwaysB);
    configure(&component, 7, dir.path(), true);
    index(&component);
    let (request, body) = resolve_request(ENGINE, 7, b"use crate::b::Item;\n");
    let Ok(Response::Resolved(result)) = call_with_body(&component, &request, &body) else {
        panic!("a resolved answer");
    };
    let [FileOutcome::Facts(facts)] = result.items.as_slice() else {
        panic!("facts, got {:?}", result.items);
    };
    // `b` and `Item` each resolve to the span 0..2 of `a.rs`, which neither starts at.
    assert_eq!(facts.intra.len(), 2, "{:?}", facts.intra);
    assert_eq!(facts.engine_tag.as_deref(), Some("resolver-rust@0.0.0"));
}

#[test]
fn should_fail_a_file_whose_range_lies_outside_the_body() {
    let dir = repo();
    let component = RustComponent::new(AlwaysB);
    configure(&component, 7, dir.path(), true);
    let (request, _) = resolve_request(ENGINE, 7, b"use crate::b::Item;\n");
    let Ok(Response::Resolved(result)) = call_with_body(&component, &request, b"short") else {
        panic!("a resolved answer");
    };
    assert!(matches!(result.items.as_slice(), [FileOutcome::Failed(reason)] if reason.contains("outside")));
}

#[test]
fn should_refuse_a_file_batch_for_another_engine_or_configuration() {
    let component = RustComponent::new(AlwaysB);
    let (other_engine, body) = resolve_request("ty", 0, b"x");
    assert!(
        call_with_body(&component, &other_engine, &body)
            .unwrap_err()
            .contains("`ty`")
    );
    let (stale, body) = resolve_request(ENGINE, 3, b"x");
    assert!(
        call_with_body(&component, &stale, &body)
            .unwrap_err()
            .contains("configuration 3")
    );
}

#[test]
fn should_refuse_a_request_that_is_neither_a_module_lookup_nor_a_file_batch() {
    let component = RustComponent::new(AlwaysB);
    let error = call(
        &component,
        Request::Tokenize(TokenizeBatch {
            config_id: 0,
            engine: ENGINE.to_owned(),
            texts: Vec::new(),
        }),
    )
    .unwrap_err();
    assert!(error.contains("module lookups and Rust file facts only"), "{error}");
}

#[test]
fn should_fail_the_call_with_the_memory_message_and_run_the_exit_hook() {
    static EXITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = repo();
    let component = RustComponent::new(AlwaysB).on_memory(|| {
        EXITS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    let toml = format!(
        "root = {:?}\n[code_intel.rust_analyzer]\nenabled = true\n[components.limits]\nmemory_mb = 1\n",
        dir.path().to_str().expect("a utf-8 temp path")
    );
    let configured = Request::Configure(Configure {
        config_id: 7,
        fingerprint: String::new(),
        toml,
    });
    assert!(matches!(call(&component, configured), Ok(Response::Configured)));
    index(&component);
    let error = call(&component, batch(ENGINE, 7));
    if crate::memory::resident_mb().is_some() {
        let error = error.unwrap_err();
        assert!(
            error.starts_with("memory:") && error.contains("`memory_mb` under `[components.limits]`"),
            "{error}"
        );
        assert_eq!(EXITS.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}

#[test]
fn should_refuse_a_body() {
    let component = RustComponent::new(AlwaysB);
    let header = encode_request(&Request::Shutdown).expect("encode request");
    assert!(component.call(&header, b"x").is_err());
}
