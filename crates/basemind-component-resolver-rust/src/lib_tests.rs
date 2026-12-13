//! The component over the protocol methods: describe, configure, index and resolve.

use std::path::Path;

use basemind_component_protocol::{
    BasemindComponent, Configure, ModuleBatch, ModuleIndex, ModuleItem, PROTOCOL_VERSION, Request, ResolveBatch,
    Response, decode_describe, decode_response, encode_request,
};
use tempfile::TempDir;

use super::{ENGINE, ENGINE_VERSION, RustComponent};
use crate::analyzer::{Analyzer, AnalyzerError, Loader, Unavailable};
use crate::settings::Settings;

/// An engine that resolves every path to `b.rs`.
struct AlwaysB;

struct AlwaysBAnalyzer;

impl Analyzer for AlwaysBAnalyzer {
    fn definition_file(&mut self, _importer: &str, _offset: usize) -> Result<Option<String>, AnalyzerError> {
        Ok(Some("b.rs".to_owned()))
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
    let capability = &describe.capabilities[0];
    assert_eq!(capability.capability, "resolve.module");
    assert_eq!(capability.languages, ["rust"]);
    assert_eq!(capability.engine, ENGINE);
    assert_eq!(capability.engine_version, ENGINE_VERSION);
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

#[test]
fn should_refuse_a_request_that_is_not_a_module_lookup() {
    let component = RustComponent::new(AlwaysB);
    let error = call(
        &component,
        Request::Resolve(ResolveBatch {
            config_id: 0,
            engine: ENGINE.to_owned(),
            threads: 0,
            files: Vec::new(),
        }),
    )
    .unwrap_err();
    assert!(error.contains("module lookups only"), "{error}");
}

#[test]
fn should_refuse_a_body() {
    let component = RustComponent::new(AlwaysB);
    let header = encode_request(&Request::Shutdown).expect("encode request");
    assert!(component.call(&header, b"x").is_err());
}
