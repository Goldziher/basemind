//! The root feature map's component-bundle contract (epic #843, #853/#854/#855): each `bundle-*`
//! feature links one component's in-core stack, `full` is their union, `slim` carries none of them,
//! and the cargo-features reference agrees with the manifest about what `full` enables.

use std::collections::{BTreeSet, VecDeque};
use toml::Value;

fn features() -> toml::map::Map<String, Value> {
    let manifest: Value = toml::from_str(include_str!("../Cargo.toml")).expect("Cargo.toml parses");
    manifest["features"].as_table().expect("a [features] table").clone()
}

/// Every root feature `name` enables, transitively. Entries that name a dependency or an engine
/// feature (`dep:x`, `crate/feature`) are not root features and are skipped.
fn closure(features: &toml::map::Map<String, Value>, name: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([name.to_string()]);
    while let Some(current) = queue.pop_front() {
        if !seen.insert(current.clone()) {
            continue;
        }
        let Some(entries) = features.get(&current).and_then(Value::as_array) else {
            continue;
        };
        for entry in entries {
            let name = entry.as_str().expect("feature entries are strings");
            if features.contains_key(name) {
                queue.push_back(name.to_string());
            }
        }
    }
    seen
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|name| (*name).to_string()).collect()
}

#[test]
fn bundle_semantic_maps_the_semantic_stack() {
    let features = features();
    let enabled = closure(&features, "bundle-semantic");
    for name in ["intelligence", "code-search", "memory", "documents-ner", "tokenizer"] {
        assert!(enabled.contains(name), "bundle-semantic must enable {name}");
    }
    for name in ["documents-ocr", "documents-heic", "code-intel-python"] {
        assert!(!enabled.contains(name), "bundle-semantic must not enable {name}");
    }
}

#[test]
fn bundle_documents_maps_the_documents_stack() {
    let features = features();
    let enabled = closure(&features, "bundle-documents");
    for name in ["documents", "documents-ocr", "documents-heic", "intelligence"] {
        assert!(enabled.contains(name), "bundle-documents must enable {name}");
    }
    for name in ["memory", "code-search", "code-intel-python"] {
        assert!(!enabled.contains(name), "bundle-documents must not enable {name}");
    }
}

#[test]
fn bundle_resolver_python_maps_the_python_resolver() {
    let features = features();
    let enabled = closure(&features, "bundle-resolver-python");
    assert!(enabled.contains("code-intel-python"));
    assert!(enabled.contains("code-intel-stack"));
    for name in ["documents", "memory", "code-search", "intelligence"] {
        assert!(!enabled.contains(name), "bundle-resolver-python must not enable {name}");
    }
}

#[test]
fn slim_carries_no_bundled_engine_and_full_is_the_union() {
    let features = features();
    assert_eq!(
        closure(&features, "slim"),
        names(&["slim", "comms", "code-intel-js", "code-intel-stack"])
    );
    assert_eq!(closure(&features, "default"), names(&["default"]));

    let full = closure(&features, "full");
    assert_eq!(
        full,
        names(&[
            "full",
            "bundle-semantic",
            "bundle-documents",
            "bundle-resolver-python",
            "intelligence",
            "tokenizer",
            "documents",
            "documents-ocr",
            "documents-heic",
            "documents-ner",
            "code-search",
            "memory",
            "comms",
            "code-intel",
            "code-intel-js",
            "code-intel-stack",
            "code-intel-python",
            "code-intel-graphql",
            "code-intel-php",
            "code-intel-ruby",
            "code-intel-proto",
            "code-intel-starlark",
            "code-intel-solidity",
            "code-intel-scip",
            "sql-ast",
        ])
    );
}

/// The root-crate table in the cargo-features reference names every bundle feature and its
/// "In `full`" column matches the manifest's closure.
#[test]
fn cargo_features_reference_matches_the_manifest() {
    let features = features();
    let full = closure(&features, "full");
    let docs = include_str!("../website/src/content/docs/reference/cargo-features.md");
    let root_section = docs
        .split("## The `basemind` crate")
        .nth(1)
        .and_then(|rest| rest.split("## The `basemind-engine` crate").next())
        .expect("the basemind crate section");

    let mut documented = BTreeSet::new();
    for line in root_section.lines().filter(|line| line.starts_with("| `")) {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        let name = cells[1].trim_matches('`');
        documented.insert(name.to_string());
        if name == "full" || !features.contains_key(name) {
            continue;
        }
        let in_full = cells[cells.len() - 2].starts_with("yes");
        assert_eq!(
            full.contains(name),
            in_full,
            "cargo-features.md says {name} in full = {in_full}, but the manifest disagrees"
        );
    }
    for name in ["bundle-semantic", "bundle-documents", "bundle-resolver-python"] {
        assert!(documented.contains(name), "cargo-features.md has no row for {name}");
    }
}
