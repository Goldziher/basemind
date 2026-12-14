use std::path::Path;

use super::*;
use crate::intel::module_namespaces::NamespaceIndex;

fn import(fqn: &str) -> ImportEdge {
    ImportEdge {
        local: fqn.to_string(),
        specifier: fqn.to_string(),
        imported: Some(fqn.to_string()),
        is_type: false,
        local_start: 0,
        module_only: false,
    }
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn resolve(resolver: &PhpResolver, root: &Path, importer: &str, fqn: &str) -> (Option<String>, ProbeSet) {
    let mut probes = ProbeSet::default();
    let hit = resolver
        .resolve(root, importer, &import(fqn), &mut probes)
        .map(|rel| rel.as_str().unwrap().to_string());
    (hit, probes)
}

#[test]
fn a_psr4_root_places_a_class_and_the_probes_are_recorded() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "composer.json",
        r#"{"autoload":{"psr-4":{"Acme\\":"src/"}}}"#,
    );
    write(dir.path(), "src/Models/User.php", "");
    let resolver = PhpResolver::default();
    let (hit, probes) = resolve(&resolver, dir.path(), "src/App.php", "Acme\\Models\\User");
    assert_eq!(hit.as_deref(), Some("src/Models/User.php"));
    assert!(probes.contains("composer.json"));
    assert!(probes.contains("src/Models/User.php"));
}

#[test]
fn a_missing_psr4_file_is_recorded_so_adding_it_restitches() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "composer.json",
        r#"{"autoload":{"psr-4":{"Acme\\":"src/"}}}"#,
    );
    let resolver = PhpResolver::default();
    let (hit, probes) = resolve(&resolver, dir.path(), "src/App.php", "Acme\\Models\\Gone");
    assert_eq!(hit, None);
    assert!(probes.contains("src/Models/Gone.php"));
}

#[test]
fn a_nested_manifest_anchors_its_roots_to_its_own_directory() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "packages/api/composer.json",
        r#"{"autoload":{"psr-4":{"App\\":"src/"}}}"#,
    );
    write(dir.path(), "packages/api/src/Models/User.php", "");
    write(dir.path(), "src/Models/User.php", "");
    let resolver = PhpResolver::default();
    let (hit, probes) = resolve(&resolver, dir.path(), "packages/api/src/App.php", "App\\Models\\User");
    assert_eq!(hit.as_deref(), Some("packages/api/src/Models/User.php"));
    assert!(
        !probes.contains("composer.json"),
        "no manifest above the package is read"
    );
}

#[test]
fn a_manifest_is_read_once_but_recorded_for_every_importer() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "composer.json",
        r#"{"autoload":{"psr-4":{"Acme\\":"src/"}}}"#,
    );
    write(dir.path(), "src/A.php", "");
    let resolver = PhpResolver::default();
    let (first, _) = resolve(&resolver, dir.path(), "src/X.php", "Acme\\A");
    std::fs::remove_file(dir.path().join("composer.json")).unwrap();
    let (second, probes) = resolve(&resolver, dir.path(), "src/Y.php", "Acme\\A");
    assert_eq!(first.as_deref(), Some("src/A.php"));
    assert_eq!(second.as_deref(), Some("src/A.php"));
    assert!(probes.contains("composer.json"));
}

#[test]
fn the_namespace_index_places_a_function_no_psr4_root_maps() {
    let dir = tempfile::tempdir().unwrap();
    let resolver = PhpResolver {
        namespaces: Arc::new(NamespaceIndex::from_rows(&[(
            "lib/helpers.php",
            "App\\Support",
            &["format"],
        )])),
        ..PhpResolver::default()
    };
    let (hit, _) = resolve(&resolver, dir.path(), "src/App.php", "App\\Support\\format");
    assert_eq!(hit.as_deref(), Some("lib/helpers.php"));
}

#[test]
fn a_name_two_files_declare_is_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let resolver = PhpResolver {
        namespaces: Arc::new(NamespaceIndex::from_rows(&[
            ("a/one.php", "App", &["dup"]),
            ("b/two.php", "App", &["dup"]),
        ])),
        ..PhpResolver::default()
    };
    let (hit, _) = resolve(&resolver, dir.path(), "src/App.php", "App\\dup");
    assert_eq!(hit, None);
}

#[test]
fn a_global_name_resolves_to_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "composer.json",
        r#"{"autoload":{"psr-4":{"Acme\\":"src/"}}}"#,
    );
    let (hit, _) = resolve(&PhpResolver::default(), dir.path(), "src/App.php", "strlen");
    assert_eq!(hit, None);
}
