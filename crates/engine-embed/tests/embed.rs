//! What an embedder does with the engine crate alone: install the process configuration, open a
//! workspace over a fixture repository (it scans it), then ask for an outline and for the callers of a function.

use std::path::Path;
use std::sync::Arc;

use basemind_engine::config::Config;
use basemind_engine::config::engine::EngineConfig;
use basemind_engine::data_root::DataRoot;
use basemind_engine::engine::types::code::CodeOutlineParams;
use basemind_engine::engine::types::refs::CodeRefsParams;
use basemind_engine::engine::workspace::{ConfigSource, WorkspaceSpec};
use basemind_engine::engine::{Engine, Workspace};
use basemind_engine::path::RelPath;

const FIXTURE: &str = "pub fn helper() {}\n\npub fn driver() {\n    helper();\n}\n";

fn fixture_repo(root: &Path) {
    std::fs::write(root.join("lib.rs"), FIXTURE).expect("write the fixture file");
}

fn scanned_workspace(engine: &Engine, root: &Path, config: Config) -> Workspace {
    let spec = WorkspaceSpec::path(root)
        .config(ConfigSource::Explicit(Arc::new(config)))
        .run_boot_scan(true);
    Workspace::open(engine, spec).expect("open the workspace and scan the fixture repository")
}

#[test]
fn a_program_scans_and_queries_a_repository_through_the_engine_crate_alone() {
    let data = tempfile::tempdir().expect("data home");
    let engine = Engine::new(EngineConfig::new(DataRoot::new(data.path()))).expect("install the engine configuration");
    let repo = tempfile::tempdir().expect("fixture repository");
    fixture_repo(repo.path());

    let workspace = scanned_workspace(&engine, repo.path(), Config::with_defaults());

    let outline = workspace
        .code_outline(CodeOutlineParams {
            path: RelPath::from("lib.rs"),
            limit: None,
            cursor: None,
            max_tokens: None,
        })
        .expect("outline of the fixture file");
    let names: Vec<&str> = outline.symbols.iter().map(|symbol| symbol.name.as_str()).collect();
    assert_eq!(names, ["helper", "driver"]);

    let callers = workspace
        .code_refs(CodeRefsParams {
            name: Some("helper".to_owned()),
            relation: None,
            path: None,
            line: None,
            column: None,
            depth: None,
            match_mode: None,
            limit: None,
            cursor: None,
            max_tokens: None,
            resolution: None,
            changed: None,
        })
        .expect("callers of helper");
    let wire = serde_json::to_value(&callers).expect("serialize the callers");
    assert!(
        wire.to_string().contains("lib.rs"),
        "the call to helper sits in lib.rs: {wire}"
    );
}
