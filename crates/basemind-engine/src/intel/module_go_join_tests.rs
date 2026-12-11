//! Tests of the package join.

use super::*;
use crate::intel::model::ExportEdge;

fn file(path: &str, package: &str, exports: &[(&str, u32)]) -> Arc<GoFile> {
    Arc::new(GoFile {
        declaring: DeclaringFile {
            path: path.to_string(),
            exports: exports
                .iter()
                .map(|(name, name_start)| ExportEdge {
                    name: (*name).to_string(),
                    name_start: *name_start,
                })
                .collect(),
        },
        package: package.to_string(),
    })
}

fn unbound(path: &[&str], start: u32) -> UnboundRef {
    UnboundRef {
        path: path.iter().map(|segment| (*segment).to_string()).collect(),
        start,
        end: start + 1,
    }
}

fn import(local: &str, specifier: &str, module_only: bool) -> ImportEdge {
    ImportEdge {
        local: local.to_string(),
        specifier: specifier.to_string(),
        imported: None,
        is_type: false,
        local_start: 0,
        module_only,
    }
}

fn edge(use_start: u32, def: &str, def_start: u32) -> JoinedEdge {
    JoinedEdge {
        use_start,
        def: def.to_string(),
        def_start,
    }
}

fn no_imports(_: &str) -> Vec<Arc<GoFile>> {
    Vec::new()
}

#[test]
fn a_bare_name_binds_to_every_declaration_of_the_package_but_the_importers_own() {
    let siblings = [
        file("svc/run.go", "svc", &[("Run", 5)]),
        file("svc/types.go", "svc", &[("Store", 11), ("helper", 40)]),
        file("svc/linux.go", "svc", &[("platform", 3)]),
        file("svc/other.go", "svc", &[("platform", 8)]),
        file("svc/run_test.go", "svc", &[("fixture", 9)]),
    ];
    let edges = bind(
        "svc/run.go",
        "svc",
        &[
            unbound(&["Store"], 100),
            unbound(&["platform"], 120),
            unbound(&["fixture"], 130),
            unbound(&["Run"], 140),
            unbound(&["nowhere"], 150),
        ],
        &[],
        &siblings,
        &mut no_imports,
    );
    assert_eq!(
        edges,
        [
            edge(100, "svc/types.go", 11),
            edge(120, "svc/linux.go", 3),
            edge(120, "svc/other.go", 8),
            edge(130, "svc/run_test.go", 9),
        ]
    );
}

#[test]
fn an_external_test_package_is_a_package_of_its_own() {
    let siblings = [
        file("svc/types.go", "svc", &[("helper", 4)]),
        file("svc/ext_test.go", "svc_test", &[("setup", 7)]),
        file("svc/more_test.go", "svc_test", &[("other", 2)]),
    ];
    let from_external = bind(
        "svc/ext_test.go",
        "svc_test",
        &[unbound(&["helper"], 1), unbound(&["other"], 2)],
        &[],
        &siblings,
        &mut no_imports,
    );
    assert_eq!(from_external, [edge(2, "svc/more_test.go", 2)]);
    let from_package = bind(
        "svc/types.go",
        "svc",
        &[unbound(&["setup"], 1)],
        &[],
        &siblings,
        &mut no_imports,
    );
    assert!(from_package.is_empty());
}

#[test]
fn a_qualified_name_binds_to_the_exports_of_the_files_its_import_resolved_to() {
    let imports = [
        import("a", "example.com/m/a", false),
        import("bb", "example.com/m/b", false),
        import("", "example.com/m/c", true),
    ];
    let mut asked = Vec::new();
    let edges = bind(
        "app/main.go",
        "main",
        &[
            unbound(&["a", "New"], 10),
            unbound(&["bb", "New"], 20),
            unbound(&["bb", "hidden"], 30),
            unbound(&["a", "Missing"], 40),
        ],
        &imports,
        &[file("app/main.go", "main", &[("main", 1)])],
        &mut |specifier: &str| {
            asked.push(specifier.to_string());
            match specifier {
                "example.com/m/a" => vec![file("a/a.go", "a", &[("New", 6), ("hidden", 20)])],
                "example.com/m/b" => vec![file("b/b.go", "b", &[("New", 7), ("hidden", 25)])],
                _ => Vec::new(),
            }
        },
    );
    assert_eq!(edges, [edge(10, "a/a.go", 6), edge(20, "b/b.go", 7)]);
    assert!(!asked.iter().any(|specifier| specifier == "example.com/m/c"));
}

#[test]
fn a_name_the_import_does_not_bind_is_looked_up_in_the_package_instead() {
    let edges = bind(
        "svc/run.go",
        "svc",
        &[unbound(&["Store", "Get"], 10)],
        &[import("fmt", "fmt", false)],
        &[file("svc/types.go", "svc", &[("Store", 1), ("Store.Get", 30)])],
        &mut no_imports,
    );
    assert_eq!(edges, [edge(10, "svc/types.go", 30)]);
}
