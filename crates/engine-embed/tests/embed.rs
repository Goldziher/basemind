//! What an embedder does with the engine crate alone: install the process configuration, scan a
//! fixture repository into a `Store`, open a workspace over it, then ask for an outline and for the
//! callers of a function. The scan and the store open go through the facade's own signatures, so a
//! type the facade names but does not export fails to compile here.

use std::path::Path;
use std::sync::{Arc, LazyLock};

use basemind_engine::api::types::code::CodeOutlineParams;
use basemind_engine::api::types::refs::CodeRefsParams;
use basemind_engine::api::{
    Config, ConfigSource, DataRoot, EmbedMode, Engine, EngineConfig, EngineError, RelPath, ScanError, ScanReport,
    ScanSource, Store, StoreError, VIEW_WORKING, Workspace, WorkspaceSpec, retrieval_wiring, scan,
};

/// One data home and one engine for every test in this binary: `Engine::new` keeps the first
/// configuration of the process and refuses a different data home.
static SHARED: LazyLock<(tempfile::TempDir, Engine)> = LazyLock::new(|| {
    let data = tempfile::tempdir().expect("data home");
    let engine = Engine::new(EngineConfig::new(DataRoot::new(data.path()))).expect("install the engine configuration");
    (data, engine)
});

fn engine() -> &'static Engine {
    &SHARED.1
}

const FIXTURE: &str = "pub fn helper() {}\n\npub fn driver() {\n    helper();\n}\n";

fn fixture_repo(root: &Path) {
    std::fs::write(root.join("lib.rs"), FIXTURE).expect("write the fixture file");
}

fn open_store(root: &Path) -> Result<Store, StoreError> {
    Store::open(root, VIEW_WORKING)
}

fn scan_fixture(root: &Path, config: &Config) -> Result<ScanReport, ScanError> {
    let mut store = open_store(root)?;
    scan(
        root,
        &mut store,
        config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        retrieval_wiring::backend(),
    )
}

fn scanned_workspace(engine: &Engine, root: &Path, config: Config) -> Workspace {
    let spec = WorkspaceSpec::path(root)
        .config(ConfigSource::Explicit(Arc::new(config)))
        .run_boot_scan(true);
    Workspace::open(engine, spec).expect("open the workspace and scan the fixture repository")
}

#[test]
fn a_program_scans_and_queries_a_repository_through_the_engine_crate_alone() {
    let engine = engine();
    let repo = tempfile::tempdir().expect("fixture repository");
    fixture_repo(repo.path());

    let config = Config::with_defaults();
    let report = scan_fixture(repo.path(), &config).expect("scan the fixture repository");
    assert!(
        report.stats.scanned >= 1,
        "the fixture file is scanned: {}",
        report.stats.scanned
    );

    let workspace = scanned_workspace(engine, repo.path(), config);

    let outline = workspace
        .code_outline(CodeOutlineParams {
            path: RelPath::from("lib.rs"),
            limit: None,
            cursor: None,
            max_tokens: None,
            encoding: Default::default(),
            metrics: None,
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
            encoding: Default::default(),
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

#[test]
fn a_workspace_with_no_repository_refuses_to_index_a_revision() {
    let engine = engine();
    let repo = tempfile::tempdir().expect("fixture directory");
    fixture_repo(repo.path());
    // A directory that is no git repository is a workspace root only with a basemind config in it.
    std::fs::write(repo.path().join("basemind.toml"), "").expect("write the config marker");
    let workspace = scanned_workspace(engine, repo.path(), Config::with_defaults());

    let error = workspace
        .index_revision("HEAD")
        .expect_err("a directory with no repository has no revision to index");
    assert!(matches!(error, EngineError::Unavailable(_)), "{error:?}");
}
