//! `code impact` callers across files through the import join: a use of an imported name is proven
//! to bind to the declaration the import names, and one the join cannot follow stays a name match.

use super::*;
use crate::engine::ops::graph_report::tests::{scanned_workspace, write};

fn symbol_impact(ws: &Workspace, name: &str) -> ImpactResponse {
    ws.code_impact(ImpactParams {
        symbol: Some(name.to_string()),
        ..ImpactParams::default()
    })
    .expect("impact")
}

/// Every caller as `(file, line, resolution)`.
fn callers(impact: &ImpactResponse) -> Vec<(String, u32, String)> {
    impact
        .callers
        .iter()
        .map(|caller| (caller.path.to_string(), caller.line, caller.resolution.clone()))
        .collect()
}

fn crate_with(files: &[(&str, &str)]) -> (tempfile::TempDir, Workspace) {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "basemind.toml", "");
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    for (path, body) in files {
        write(dir.path(), path, body);
    }
    let ws = scanned_workspace(dir.path(), false);
    (dir, ws)
}

#[test]
fn a_rust_use_binds_to_the_item_its_use_path_names() {
    let (_dir, ws) = crate_with(&[
        ("src/lib.rs", "mod inner;\nmod user;\n"),
        ("src/inner.rs", "pub fn thing() {}\n"),
        (
            "src/user.rs",
            "use crate::inner::thing;\npub fn go() {\n    thing();\n    thing();\n}\n",
        ),
    ]);
    let impact = symbol_impact(&ws, "thing");
    assert_eq!(
        callers(&impact),
        [
            ("src/user.rs".to_string(), 3, "imported".to_string()),
            ("src/user.rs".to_string(), 4, "imported".to_string())
        ]
    );
    assert!(
        impact.callers.iter().all(|caller| caller.proven),
        "{:?}",
        impact.callers
    );
}

#[test]
fn a_rust_grouped_use_binds_each_name_to_its_item() {
    let (_dir, ws) = crate_with(&[
        ("src/lib.rs", "mod inner;\nmod user;\n"),
        ("src/inner.rs", "pub fn thing() {}\npub fn other() {}\n"),
        (
            "src/user.rs",
            "use crate::inner::{thing, other};\npub fn go() {\n    thing();\n    other();\n}\n",
        ),
    ]);
    assert_eq!(
        callers(&symbol_impact(&ws, "thing")),
        [("src/user.rs".to_string(), 3, "imported".to_string())]
    );
    assert_eq!(
        callers(&symbol_impact(&ws, "other")),
        [("src/user.rs".to_string(), 4, "imported".to_string())]
    );
}

#[test]
fn a_rust_name_imported_through_a_re_export_binds_to_the_item_behind_it() {
    let (_dir, ws) = crate_with(&[
        ("src/lib.rs", "mod inner;\nmod facade;\nmod user;\n"),
        ("src/inner.rs", "pub fn thing() {}\n"),
        ("src/facade.rs", "pub use crate::inner::thing;\n"),
        (
            "src/user.rs",
            "use crate::facade::thing;\npub fn go() {\n    thing();\n}\n",
        ),
    ]);
    let impact = symbol_impact(&ws, "thing");
    assert_eq!(
        callers(&impact),
        [("src/user.rs".to_string(), 3, "imported".to_string())],
        "the join follows the facade's `pub use` to the item behind it"
    );
}

/// The Kotlin grammar is a downloaded pack, so a run without it says so instead of passing.
fn kotlin_available() -> bool {
    let _ = crate::lang::ensure_grammars();
    if crate::lang::language("kotlin").is_ok() {
        return true;
    }
    crate::testing::unavailable("BASEMIND_TEST_ALLOW_NO_GRAMMAR", "the kotlin grammar is unavailable");
    false
}

#[test]
fn a_kotlin_use_binds_to_the_declaration_its_import_names() {
    if !kotlin_available() {
        return;
    }
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "basemind.toml", "");
    write(dir.path(), "src/acme/Util.kt", "package com.acme\n\nfun helper() {}\n");
    write(
        dir.path(),
        "src/app/App.kt",
        "package com.app\n\nimport com.acme.helper\n\nfun run() {\n    helper()\n}\n",
    );
    let ws = scanned_workspace(dir.path(), false);
    let impact = symbol_impact(&ws, "helper");
    assert_eq!(
        callers(&impact),
        [("src/app/App.kt".to_string(), 6, "imported".to_string())]
    );
}
