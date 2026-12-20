//! The route table is read from the persisted name list when that shows the corpus holds no route,
//! so a lookup that only needs routes never builds the term index.

use std::path::Path;

use super::MapCache;
use crate::extract::{FileMapL1, Symbol, SymbolKind};
use crate::path::RelPath;

fn symbol(name: &str, kind: SymbolKind, handler: Option<&str>) -> Symbol {
    Symbol {
        name: name.to_string(),
        kind,
        start_byte: 7,
        end_byte: 9,
        start_row: 2,
        start_col: 1,
        signature: handler.map(str::to_string),
        decorators: Vec::new(),
        scope: Default::default(),
    }
}

fn outline(symbols: Vec<Symbol>) -> FileMapL1 {
    FileMapL1 {
        schema_ver: crate::extract::SCHEMA_VER,
        language: "rust".into(),
        size_bytes: 0,
        had_errors: false,
        error_count: 0,
        symbols,
        imports: Vec::new(),
        implementations: Vec::new(),
        rationale: Vec::new(),
        extract_epoch: crate::extract::EXTRACT_EPOCH,
    }
}

fn plain() -> Vec<(RelPath, FileMapL1)> {
    vec![
        (
            RelPath::from("a.rs"),
            outline(vec![symbol("show_user", SymbolKind::Function, None)]),
        ),
        (
            RelPath::from("b.rs"),
            outline(vec![symbol("Store", SymbolKind::Struct, None)]),
        ),
    ]
}

fn with_routes() -> Vec<(RelPath, FileMapL1)> {
    let mut files = plain();
    files.push((
        RelPath::from("api.rs"),
        outline(vec![
            symbol("GET /users/:param", SymbolKind::Route, Some("show_user")),
            symbol("POST /users", SymbolKind::Route, Some("create_user")),
            symbol("helper", SymbolKind::Function, None),
        ]),
    ));
    files
}

/// A map over `files` whose term index and name list are persisted at `dir`, and a second map over
/// the same files that has built nothing: the state of a reopened store.
fn reopened(files: impl Fn() -> Vec<(RelPath, FileMapL1)>, dir: &Path) -> MapCache {
    let sidecar = dir.join("term_index.bin");
    MapCache::from_synthetic(files())
        .with_terms_sidecar(sidecar.clone())
        .terms();
    MapCache::from_synthetic(files()).with_terms_sidecar(sidecar)
}

fn defs_of(cache: &MapCache) -> Vec<String> {
    cache.routes().defs().iter().map(|def| format!("{def:?}")).collect()
}

#[test]
fn a_corpus_without_routes_builds_no_term_index_for_its_route_table() {
    let dir = tempfile::tempdir().unwrap();
    let cache = reopened(plain, dir.path());
    assert!(cache.routes().defs().is_empty());
    assert!(cache.terms.get().is_none(), "the term index stays unbuilt");
}

#[test]
fn the_route_table_is_the_same_with_and_without_the_name_list() {
    for files in [plain as fn() -> _, with_routes] {
        let dir = tempfile::tempdir().unwrap();
        let gated = defs_of(&reopened(files, dir.path()));
        let ungated = defs_of(&MapCache::from_synthetic(files()));
        assert_eq!(gated, ungated);
    }
}

#[test]
fn a_corpus_with_routes_still_reads_them_through_the_term_index() {
    let dir = tempfile::tempdir().unwrap();
    let cache = reopened(with_routes, dir.path());
    let routes = cache.routes();
    let names: Vec<&str> = routes.defs().iter().map(|def| def.name.as_str()).collect();
    assert_eq!(names, ["GET /users/:param", "POST /users"]);
    assert_eq!(routes.defs()[0].handler.as_deref(), Some("show_user"));
    assert!(cache.terms.get().is_some());
}

#[test]
fn a_route_name_longer_than_the_name_list_holds_is_in_no_route_table() {
    let long = format!("GET /{}", "a".repeat(crate::engine::name_index::NAME_LEN_MAX));
    let files = move || {
        vec![(
            RelPath::from("api.rs"),
            outline(vec![symbol(&long, SymbolKind::Route, None)]),
        )]
    };
    let dir = tempfile::tempdir().unwrap();
    assert!(defs_of(&reopened(files.clone(), dir.path())).is_empty());
    assert!(defs_of(&MapCache::from_synthetic(files())).is_empty());
}
