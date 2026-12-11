//! Tests of Lua `require` resolution.

use ahash::AHashSet;

use super::*;
use crate::intel::resolver::ProbeSet;

fn require(module: &str) -> Import {
    Import {
        module: Some(module.to_string()),
        raw: format!("require(\"{module}\")"),
        start_byte: 3,
        end_byte: 3,
    }
}

/// Resolve `modules` against `indexed` files in a repository holding `luarc` (when given) as
/// `.luarc.json`; returns the targets and the probes.
fn resolve(indexed: &[&str], luarc: Option<&str>, modules: &[&str]) -> (Vec<ModuleTarget>, ProbeSet) {
    let dir = tempfile::tempdir().unwrap();
    if let Some(luarc) = luarc {
        std::fs::write(dir.path().join(LUARC), luarc).unwrap();
    }
    let files: AHashSet<String> = indexed.iter().map(|file| (*file).to_string()).collect();
    let lookup = |rel: &str| files.contains(rel);
    let imports: Vec<Import> = modules.iter().map(|module| require(module)).collect();
    let mut probes = ProbeSet::default();
    let resolved = LuaRequires::default().resolve(
        &mut Probe {
            root: dir.path(),
            indexed: &lookup,
            probes: &mut probes,
        },
        &imports,
    );
    (resolved.into_iter().map(|import| import.target).collect(), probes)
}

fn files(path: &str) -> ModuleTarget {
    ModuleTarget::Files(vec![path.to_string()])
}

#[test]
fn a_dotted_name_resolves_to_the_file_or_its_init() {
    let (targets, _) = resolve(
        &["geometry/shapes.lua", "geometry/util/init.lua"],
        None,
        &["geometry.shapes", "geometry.util"],
    );
    assert_eq!(targets, [files("geometry/shapes.lua"), files("geometry/util/init.lua")]);
}

#[test]
fn the_file_wins_over_the_init_of_the_same_name() {
    let (targets, _) = resolve(&["a.lua", "a/init.lua"], None, &["a"]);
    assert_eq!(targets, [files("a.lua")]);
}

#[test]
fn a_module_no_file_holds_is_external_and_an_empty_segment_names_none() {
    let (targets, _) = resolve(&["geometry/shapes.lua"], None, &["cjson", "geometry..shapes"]);
    assert_eq!(targets, [ModuleTarget::External, ModuleTarget::External]);
}

#[test]
fn every_candidate_and_the_config_file_are_probed() {
    let (_, probes) = resolve(&[], None, &["a.b"]);
    for probed in [".luarc.json", "a/b.lua", "a/b/init.lua"] {
        assert!(probes.contains(probed), "{probed} is not probed");
    }
}

#[test]
fn runtime_path_replaces_the_default_templates() {
    let luarc = r#"{"runtime": {"path": ["lua/?.lua", "${workspaceFolder}/src/?/init.lua", "/usr/share/lua/?.lua"]}}"#;
    let (targets, probes) = resolve(
        &["lua/a.lua", "a.lua", "src/b/init.lua"],
        Some(luarc),
        &["a", "b"],
    );
    assert_eq!(targets, [files("lua/a.lua"), files("src/b/init.lua")]);
    assert!(!probes.contains("a.lua"), "the replaced default template is not tried");
}

#[test]
fn library_directories_extend_the_default_templates() {
    let luarc = r#"{"workspace.library": ["./vendor/", "/opt/lua"]}"#;
    let (targets, _) = resolve(
        &["vendor/dkjson.lua", "vendor/pl/init.lua", "x.lua"],
        Some(luarc),
        &["dkjson", "pl", "x"],
    );
    assert_eq!(
        targets,
        [files("vendor/dkjson.lua"), files("vendor/pl/init.lua"), files("x.lua")]
    );
}

#[test]
fn an_unparsable_config_falls_back_to_the_defaults() {
    let (targets, _) = resolve(&["a.lua"], Some("{ not json"), &["a"]);
    assert_eq!(targets, [files("a.lua")]);
}
