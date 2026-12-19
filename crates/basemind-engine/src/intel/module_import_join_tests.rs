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
        &mut corpus(vec![
            file("src/lib.rs", &[("ay", 5)]),
            file("src/main.rs", &[("ay", 9)]),
        ]),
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

/// What a file forwards: `(file, name asked, file behind, name there)`.
type Forward = (String, String, String, String);

fn forward(from: &str, asked: &str, to: &str, there: &str) -> Forward {
    (from.into(), asked.into(), to.into(), there.into())
}

/// A corpus whose files forward names.
struct Facades {
    rows: Vec<Arc<DeclaringFile>>,
    forwards: Vec<Forward>,
}

impl Lookup for Facades {
    fn declaring(&mut self, path: &str) -> Arc<DeclaringFile> {
        self.rows
            .iter()
            .find(|row| row.path == path)
            .cloned()
            .unwrap_or_else(|| file(path, &[]))
    }

    fn forwarded(&mut self, path: &str, name: &str) -> Vec<(String, String)> {
        self.forwards
            .iter()
            .filter(|(from, asked, _, _)| from == path && asked == name)
            .map(|(_, _, to, there)| (to.clone(), there.clone()))
            .collect()
    }
}

fn bind_through(facades: &mut Facades, target: &str) -> Vec<JoinedEdge> {
    bind_following(
        "src/c.rs",
        &[import("ay", "crate::facade::ay", Some("ay"), 10)],
        &[used(40, 10)],
        &[resolved("crate::facade::ay", files(&[target]))],
        facades,
    )
}

#[test]
fn an_import_through_a_re_export_binds_to_the_definition_behind_it() {
    let mut facades = Facades {
        rows: vec![file("src/facade.rs", &[]), file("src/a.rs", &[("ay", 21)])],
        forwards: vec![forward("src/facade.rs", "ay", "src/a.rs", "ay")],
    };
    assert_eq!(
        bind_through(&mut facades, "src/facade.rs"),
        [edge(10, "src/a.rs", 21), edge(40, "src/a.rs", 21)]
    );
}

#[test]
fn a_re_export_under_another_name_binds_the_name_it_forwards() {
    let mut facades = Facades {
        rows: vec![file("src/a.rs", &[("original", 7), ("ay", 99)])],
        forwards: vec![forward("src/facade.rs", "ay", "src/a.rs", "original")],
    };
    assert_eq!(
        bind_through(&mut facades, "src/facade.rs"),
        [edge(10, "src/a.rs", 7), edge(40, "src/a.rs", 7)]
    );
}

#[test]
fn a_chain_of_facades_binds_to_the_last_definition() {
    let mut facades = Facades {
        rows: vec![file("src/a.rs", &[("ay", 3)])],
        forwards: vec![
            forward("src/outer.rs", "ay", "src/inner.rs", "ay"),
            forward("src/inner.rs", "ay", "src/a.rs", "ay"),
        ],
    };
    assert_eq!(
        bind_through(&mut facades, "src/outer.rs"),
        [edge(10, "src/a.rs", 3), edge(40, "src/a.rs", 3)]
    );
}

#[test]
fn a_file_that_exports_the_name_is_not_asked_to_forward_it() {
    let mut facades = Facades {
        rows: vec![file("src/facade.rs", &[("ay", 1)]), file("src/a.rs", &[("ay", 21)])],
        forwards: vec![forward("src/facade.rs", "ay", "src/a.rs", "ay")],
    };
    assert_eq!(
        bind_through(&mut facades, "src/facade.rs"),
        [edge(10, "src/facade.rs", 1), edge(40, "src/facade.rs", 1)]
    );
}

#[test]
fn a_cycle_of_re_exports_binds_nothing_and_ends() {
    let mut facades = Facades {
        rows: Vec::new(),
        forwards: vec![
            forward("src/one.rs", "ay", "src/two.rs", "ay"),
            forward("src/two.rs", "ay", "src/one.rs", "ay"),
        ],
    };
    assert!(bind_through(&mut facades, "src/one.rs").is_empty());
}

#[test]
fn a_chain_longer_than_the_hop_limit_binds_nothing() {
    let names: Vec<String> = (0..=MAX_REEXPORT_HOPS + 1).map(|n| format!("src/f{n}.rs")).collect();
    let forwards: Vec<Forward> = names
        .windows(2)
        .map(|pair| forward(&pair[0], "ay", &pair[1], "ay"))
        .collect();
    let last = names.last().expect("last").as_str();
    let mut facades = Facades {
        rows: vec![file(last, &[("ay", 5)])],
        forwards,
    };
    assert!(bind_through(&mut facades, "src/f0.rs").is_empty());
}

#[test]
fn a_re_export_reaching_no_definition_binds_nothing() {
    let mut facades = Facades {
        rows: vec![file("src/a.rs", &[("other", 4)])],
        forwards: vec![forward("src/facade.rs", "ay", "src/a.rs", "ay")],
    };
    assert!(bind_through(&mut facades, "src/facade.rs").is_empty());
}

fn unbound(name: &str, start: u32) -> UnboundRef {
    UnboundRef {
        path: vec![name.to_string()],
        start,
        end: start + name.len() as u32,
    }
}

#[test]
fn a_name_declared_once_in_the_imported_module_binds_to_it() {
    let files = [file("A.cs", &[("Widget", 7)]), file("B.cs", &[("Gadget", 9)])];
    let edges = bind_module_wide(&[unbound("Gadget", 40), unbound("Missing", 60)], &files);
    assert_eq!(edges, [edge(40, "B.cs", 9)], "an absent name binds nothing");
}

#[test]
fn a_name_declared_in_two_files_of_the_modules_binds_to_neither() {
    let files = [file("A.cs", &[("Widget", 7)]), file("B.cs", &[("Widget", 9)])];
    assert!(bind_module_wide(&[unbound("Widget", 40)], &files).is_empty());
}

#[test]
fn a_qualified_path_is_no_bare_name() {
    let files = [file("A.cs", &[("Widget", 7)])];
    let reference = UnboundRef {
        path: vec!["Core".to_string(), "Widget".to_string()],
        start: 1,
        end: 2,
    };
    assert!(bind_module_wide(&[reference], &files).is_empty());
}
