//! Tests of the import join.

use super::*;
use crate::intel::model::ExportEdge;

fn file(path: &str, exports: &[(&str, u32)]) -> Arc<DeclaringFile> {
    Arc::new(DeclaringFile {
        path: path.to_string(),
        exports: exports
            .iter()
            .map(|(name, name_start)| ExportEdge {
                name: (*name).to_string(),
                name_start: *name_start,
            })
            .collect(),
    })
}

fn import(local: &str, specifier: &str, imported: Option<&str>, local_start: u32) -> ImportEdge {
    ImportEdge {
        local: local.to_string(),
        specifier: specifier.to_string(),
        imported: imported.map(str::to_string),
        is_type: false,
        local_start,
        module_only: local.is_empty(),
    }
}

fn resolved(specifier: &str, target: ModuleTarget) -> ModuleImport {
    ModuleImport {
        anchor: 0,
        specifier: specifier.to_string(),
        target,
        kind: EdgeKinds::IMPORT,
    }
}

fn files(paths: &[&str]) -> ModuleTarget {
    ModuleTarget::Files(paths.iter().map(|path| (*path).to_string()).collect())
}

fn used(use_start: u32, def_start: u32) -> ResolvedEdge {
    ResolvedEdge {
        use_start,
        use_end: use_start + 1,
        def_start,
        def_end: def_start + 1,
    }
}

fn edge(use_start: u32, def: &str, def_start: u32) -> JoinedEdge {
    JoinedEdge {
        use_start,
        def: def.to_string(),
        def_start,
    }
}

/// The files of a corpus by path, as the store would give them.
fn corpus(rows: Vec<Arc<DeclaringFile>>) -> impl FnMut(&str) -> Arc<DeclaringFile> {
    move |path: &str| {
        rows.iter()
            .find(|row| row.path == path)
            .cloned()
            .unwrap_or_else(|| file(path, &[]))
    }
}

#[test]
fn an_import_and_every_use_of_it_bind_to_the_export_of_the_imported_name() {
    let edges = bind(
        "src/c.rs",
        &[import("ay", "crate::a::ay", Some("ay"), 10)],
        &[used(40, 10), used(55, 10), used(70, 3)],
        &[resolved("crate::a::ay", files(&["src/a.rs"]))],
        &mut corpus(vec![file("src/a.rs", &[("other", 4), ("ay", 21)])]),
    );
    assert_eq!(
        edges,
        [
            edge(10, "src/a.rs", 21),
            edge(40, "src/a.rs", 21),
            edge(55, "src/a.rs", 21)
        ],
        "the use bound to another definition (def_start 3) is not a use of the import"
    );
}

#[test]
fn an_alias_binds_the_imported_name_not_the_local_one() {
    let edges = bind(
        "src/c.rs",
        &[import("renamed", "crate::a::ay", Some("ay"), 10)],
        &[used(40, 10)],
        &[resolved("crate::a::ay", files(&["src/a.rs"]))],
        &mut corpus(vec![file("src/a.rs", &[("renamed", 1), ("ay", 21)])]),
    );
    assert_eq!(edges, [edge(10, "src/a.rs", 21), edge(40, "src/a.rs", 21)]);
}

#[test]
fn a_name_exported_by_two_target_files_binds_to_both() {
    let edges = bind(
        "src/c.rs",
        &[import("ay", "crate::ay", Some("ay"), 10)],
        &[],
        &[resolved("crate::ay", files(&["src/lib.rs", "src/main.rs"]))],
        &mut corpus(vec![file("src/lib.rs", &[("ay", 5)]), file("src/main.rs", &[("ay", 9)])]),
    );
    assert_eq!(edges, [edge(10, "src/lib.rs", 5), edge(10, "src/main.rs", 9)]);
}

#[test]
fn an_import_that_names_no_export_of_its_target_binds_nothing() {
    let rows = vec![file("src/a.rs", &[("other", 4)])];
    let target = resolved("crate::a::ay", files(&["src/a.rs"]));
    let edges = bind(
        "src/c.rs",
        &[import("ay", "crate::a::ay", Some("ay"), 10)],
        &[used(40, 10)],
        &[target],
        &mut corpus(rows),
    );
    assert!(edges.is_empty(), "{edges:?}");
}

#[test]
fn only_an_import_resolved_to_files_binds() {
    let rows = vec![file("src/a.rs", &[("ay", 21)])];
    for target in [
        ModuleTarget::External,
        ModuleTarget::Unresolved,
        ModuleTarget::SelfFile,
        ModuleTarget::InScope,
    ] {
        let edges = bind(
            "src/c.rs",
            &[import("ay", "crate::a::ay", Some("ay"), 10)],
            &[],
            &[resolved("crate::a::ay", target)],
            &mut corpus(rows.clone()),
        );
        assert!(edges.is_empty(), "{edges:?}");
    }
}

#[test]
fn a_glob_a_module_import_and_a_module_declaration_bind_nothing() {
    let rows = vec![file("src/a.rs", &[("ay", 21), ("a", 2)])];
    let mut declaration = resolved("crate::a::ay", files(&["src/a.rs"]));
    declaration.kind = EdgeKinds::MODULE_DECL;
    let edges = bind(
        "src/c.rs",
        &[
            import("", "crate::a", None, 3),
            import("a", "crate::a", None, 5),
            import("ay", "crate::a::ay", Some("ay"), 10),
        ],
        &[],
        &[resolved("crate::a", files(&["src/a.rs"])), declaration],
        &mut corpus(rows),
    );
    assert!(edges.is_empty(), "{edges:?}");
}

#[test]
fn the_importer_is_never_its_own_target() {
    let edges = bind(
        "src/a.rs",
        &[import("ay", "self::ay", Some("ay"), 10)],
        &[],
        &[resolved("self::ay", files(&["src/a.rs"]))],
        &mut corpus(vec![file("src/a.rs", &[("ay", 21)])]),
    );
    assert!(edges.is_empty(), "{edges:?}");
}
