//! Tests of Java file-level module resolution.

use ahash::AHashSet;

use super::*;
use crate::intel::resolver::ProbeSet;

/// Resolve `imports` (each `(module, raw)`) of `importer` against `files` (`(path, text)`) written
/// to a temporary repository.
fn resolve(files: &[(&str, &str)], importer: &str, imports: &[(&str, &str)]) -> (Vec<ModuleImport>, ProbeSet) {
    let dir = tempfile::tempdir().unwrap();
    for (rel, text) in files {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let indexed: AHashSet<String> = files.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let lookup = |rel: &str| indexed.contains(rel);
    let imports: Vec<Import> = imports
        .iter()
        .map(|(module, raw)| Import {
            module: Some((*module).to_string()),
            raw: (*raw).to_string(),
            start_byte: 7,
            end_byte: 7,
        })
        .collect();
    let mut probes = ProbeSet::default();
    let resolved = JavaPackages::default().resolve(
        &mut Probe {
            root: dir.path(),
            indexed: &lookup,
            probes: &mut probes,
        },
        importer,
        &imports,
    );
    (resolved, probes)
}

fn files(paths: &[&str]) -> ModuleTarget {
    ModuleTarget::Files(paths.iter().map(|path| (*path).to_string()).collect())
}

fn targets(resolved: &[ModuleImport]) -> Vec<ModuleTarget> {
    resolved.iter().map(|import| import.target.clone()).collect()
}

const APP: (&str, &str) = ("src/main/java/a/App.java", "package a;\nclass App {}\n");

#[test]
fn a_single_type_import_resolves_under_the_source_root_of_the_importer() {
    let (resolved, probes) = resolve(
        &[APP, ("src/main/java/b/c/Util.java", "package b.c;\nclass Util {}\n")],
        "src/main/java/a/App.java",
        &[("b.c.Util", "import b.c.Util;")],
    );
    assert_eq!(targets(&resolved), [files(&["src/main/java/b/c/Util.java"])]);
    assert_eq!((resolved[0].anchor, resolved[0].specifier.as_str()), (7, "b.c.Util"));
    assert!(probes.contains("src/main/java/b/c/Util.java"));
}

#[test]
fn nested_and_static_imports_resolve_to_the_enclosing_top_level_type() {
    let (resolved, _) = resolve(
        &[APP, ("src/main/java/b/C.java", "package b;\nclass C {}\n")],
        "src/main/java/a/App.java",
        &[
            ("b.C.Inner", "import b.C.Inner;"),
            ("b.C.make", "import static b.C.make;"),
            ("b.C", "import static b.C.*;"),
        ],
    );
    assert_eq!(targets(&resolved), vec![files(&["src/main/java/b/C.java"]); 3]);
}

#[test]
fn a_wildcard_import_targets_every_file_of_the_package() {
    let (resolved, probes) = resolve(
        &[
            APP,
            ("src/main/java/b/One.java", "package b;\n"),
            ("src/main/java/b/Two.java", "package b;\n"),
            ("src/main/java/b/notes.txt", ""),
            ("src/main/java/b/deep/Three.java", "package b.deep;\n"),
        ],
        "src/main/java/a/App.java",
        &[("b", "import b.*;")],
    );
    assert_eq!(
        targets(&resolved),
        [files(&["src/main/java/b/One.java", "src/main/java/b/Two.java"])]
    );
    assert!(probes.contains("src/main/java/b"));
}

#[test]
fn a_wildcard_over_a_class_resolves_to_the_class() {
    let (resolved, _) = resolve(
        &[APP, ("src/main/java/b/C.java", "package b;\n")],
        "src/main/java/a/App.java",
        &[("b.C", "import b.C.*;")],
    );
    assert_eq!(targets(&resolved), [files(&["src/main/java/b/C.java"])]);
}

#[test]
fn files_of_the_importers_package_are_targets_without_an_import() {
    let (resolved, _) = resolve(
        &[
            APP,
            ("src/main/java/a/Helper.java", "package a;\n"),
            ("src/main/java/a/Other.java", "package a;\n"),
        ],
        "src/main/java/a/App.java",
        &[],
    );
    assert_eq!(
        targets(&resolved),
        [files(&["src/main/java/a/Helper.java", "src/main/java/a/Other.java"])]
    );
    assert_eq!(resolved[0].specifier, "package a");
    assert_eq!(resolved[0].kind, EdgeKinds::PACKAGE);
}

#[test]
fn a_file_with_no_package_declaration_has_no_package_siblings() {
    let (resolved, _) = resolve(
        &[("App.java", "class App {}\n"), ("Helper.java", "class Helper {}\n")],
        "App.java",
        &[],
    );
    assert!(resolved.is_empty());
}

#[test]
fn the_source_root_comes_from_the_declared_package_not_the_layout() {
    let (resolved, _) = resolve(
        &[("gen/a/App.java", "package a;\n"), ("gen/b/Util.java", "package b;\n")],
        "gen/a/App.java",
        &[("b.Util", "import b.Util;")],
    );
    assert_eq!(targets(&resolved), [files(&["gen/b/Util.java"])]);
}

#[test]
fn jdk_and_unknown_packages_are_external_and_a_missing_repo_type_is_unresolved() {
    let (resolved, _) = resolve(
        &[APP, ("src/main/java/b/C.java", "package b;\n")],
        "src/main/java/a/App.java",
        &[
            ("java.util.List", "import java.util.List;"),
            ("javax.inject.Inject", "import javax.inject.Inject;"),
            ("org.springframework.Foo", "import org.springframework.Foo;"),
            ("b.Gone", "import b.Gone;"),
        ],
    );
    assert_eq!(
        targets(&resolved),
        [
            ModuleTarget::External,
            ModuleTarget::External,
            ModuleTarget::External,
            ModuleTarget::Unresolved,
        ]
    );
}

#[test]
fn an_import_without_a_module_name_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let lookup = |_: &str| false;
    let mut probes = ProbeSet::default();
    let import = Import {
        module: None,
        raw: "import ;".to_string(),
        start_byte: 0,
        end_byte: 0,
    };
    let resolved = JavaPackages::default().resolve(
        &mut Probe {
            root: dir.path(),
            indexed: &lookup,
            probes: &mut probes,
        },
        "A.java",
        &[import],
    );
    assert!(resolved.is_empty());
}

#[test]
fn wildcards_and_declared_roots_are_read_from_the_text() {
    assert!(is_wildcard("import a.b.*;"));
    assert!(is_wildcard("import static a.b.C.* ;"));
    assert!(!is_wildcard("import a.b.C;"));
    assert_eq!(declared_root("src/a/b", "a.b").as_deref(), Some("src"));
    assert_eq!(declared_root("a/b", "a.b").as_deref(), Some(""));
    assert_eq!(declared_root("src/x", "a.b"), None);
    assert_eq!(declared_root("src/aa/b", "a.b"), None);
}
