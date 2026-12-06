//! Swift `import Foo` resolution through the SwiftPM manifest.
//!
//! Swift names a module, not a file. The nearest `Package.swift` above the importer declares its
//! targets (`.target`, `.executableTarget`, `.testTarget`) with a name and an optional `path`; the
//! import resolves to every indexed file under that directory (`Sources/<name>` by default, or
//! `Tests/<name>` for a test target). A module the manifest does not declare is a system module or
//! a package dependency, so it is external. Without a `Package.swift` every import is external: no
//! manifest, nothing to map a module name to.
//!
//! The manifest and the target directory are recorded as probes, so adding or removing a file under
//! it, or editing the manifest, re-stitches the importer.

use ahash::AHashMap;

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join, parent_dir};
use crate::intel::resolver_io;

/// The manifest name every SwiftPM package declares its targets in.
const MANIFEST: &str = "Package.swift";

/// Resolves Swift `import` declarations through `Package.swift`.
#[derive(Debug, Default)]
pub struct SwiftPackages {
    /// Manifest path -> its targets by name; `None` when the manifest is missing or unreadable.
    packages: AHashMap<String, Option<SwiftPackage>>,
}

/// A parsed `Package.swift`: each target's name and directory.
#[derive(Debug, Clone, Default)]
struct SwiftPackage {
    targets: AHashMap<String, String>,
}

impl SwiftPackages {
    pub(crate) fn resolve(
        &mut self,
        probe: &mut Probe<'_>,
        importer: &str,
        imports: &[Import],
    ) -> Vec<ModuleImport> {
        let package = self.package_of(probe, importer);
        imports
            .iter()
            .filter_map(|import| {
                let module = import.module.as_deref()?;
                let target = match package.as_ref().and_then(|package| package.targets.get(module)) {
                    Some(dir) => target_files(probe, dir),
                    None => ModuleTarget::External,
                };
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: module.to_string(),
                    target,
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }

    /// The nearest `Package.swift` above `importer`, parsed once per pass.
    fn package_of(&mut self, probe: &mut Probe<'_>, importer: &str) -> Option<SwiftPackage> {
        let mut dir = parent_dir(importer);
        loop {
            let manifest = join(dir, MANIFEST);
            probe.record(&manifest);
            let parsed = match self.packages.get(&manifest) {
                Some(known) => known.clone(),
                None => {
                    let parsed = resolver_io::read_to_string(&probe.root.join(&manifest), resolver_io::Coverage::Probed)
                        .ok()
                        .map(|text| SwiftPackage::parse(&text));
                    self.packages.insert(manifest.clone(), parsed.clone());
                    parsed
                }
            };
            if parsed.is_some() || dir.is_empty() {
                return parsed;
            }
            dir = parent_dir(dir);
        }
    }
}

/// The indexed files under the target directory `dir`.
fn target_files(probe: &mut Probe<'_>, dir: &str) -> ModuleTarget {
    probe.probes.insert_dir(dir);
    let root = probe.root;
    let files = resolver_io::read_dir(&root.join(dir))
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".swift"))
        .map(|name| join(dir, &name))
        .filter(|file| probe.indexed(file))
        .collect::<Vec<_>>();
    if files.is_empty() {
        ModuleTarget::Unresolved
    } else {
        ModuleTarget::Files(files)
    }
}

impl SwiftPackage {
    /// The targets of a `Package.swift` text: each `.target` / `.executableTarget` / `.testTarget`
    /// call's `name` and directory.
    fn parse(text: &str) -> Self {
        let mut targets = AHashMap::new();
        let mut at = 0;
        while let Some(found) = next_target(text, at) {
            let (kind, open) = found;
            let Some(close) = matching_paren(text, open) else {
                break;
            };
            let body = &text[open + 1..close];
            at = close + 1;
            let Some(name) = string_argument(body, "name") else {
                continue;
            };
            let dir = string_argument(body, "path")
                .unwrap_or_else(|| default_dir(kind, &name));
            targets.insert(name, dir);
        }
        Self { targets }
    }
}

/// The next target call after `from`: its kind and the offset of its opening parenthesis.
fn next_target(text: &str, from: usize) -> Option<(&'static str, usize)> {
    const KINDS: [&str; 3] = [".executableTarget(", ".testTarget(", ".target("];
    KINDS
        .iter()
        .filter_map(|kind| text[from..].find(kind).map(|at| (*kind, from + at)))
        .min_by_key(|(_, at)| *at)
        .map(|(kind, at)| (kind.trim_start_matches('.').trim_end_matches('('), at + kind.len() - 1))
}

fn default_dir(kind: &str, name: &str) -> String {
    match kind {
        "testTarget" => format!("Tests/{name}"),
        _ => format!("Sources/{name}"),
    }
}

/// The offset of the `)` closing the `(` at `open`, skipping string literals.
fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut at = open;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => in_string = !in_string,
            b'\\' if in_string => at += 1,
            b'(' if !in_string => depth += 1,
            b')' if !in_string => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

/// The string literal of the `key: "value"` argument in `body`.
fn string_argument(body: &str, key: &str) -> Option<String> {
    let needle = format!("{key}:");
    let mut from = 0;
    while let Some(at) = body[from..].find(&needle) {
        let start = from + at + needle.len();
        let rest = body.get(start..)?.trim_start();
        if let Some(rest) = rest.strip_prefix('"')
            && let Some(end) = rest.find('"')
        {
            return Some(rest[..end].to_string());
        }
        from = start;
    }
    None
}

#[cfg(test)]
mod tests {
    use ahash::AHashSet;

    use super::*;
    use crate::intel::resolver::ProbeSet;

    fn import(module: &str) -> Import {
        Import {
            module: Some(module.to_string()),
            raw: format!("import {module}"),
            start_byte: 0,
            end_byte: 0,
        }
    }

    fn fixture(files: &[(&str, &str)], importer: &str, modules: &[&str]) -> (Vec<ModuleTarget>, ProbeSet) {
        let dir = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let indexed: AHashSet<String> = files
            .iter()
            .filter(|(rel, _)| rel.ends_with(".swift") && *rel != "Package.swift")
            .map(|(rel, _)| (*rel).to_string())
            .collect();
        let lookup = |rel: &str| indexed.contains(rel);
        let imports: Vec<Import> = modules.iter().map(|module| import(module)).collect();
        let mut probes = ProbeSet::default();
        let targets = SwiftPackages::default()
            .resolve(
                &mut Probe {
                    root: dir.path(),
                    indexed: &lookup,
                    probes: &mut probes,
                },
                importer,
                &imports,
            )
            .into_iter()
            .map(|import| import.target)
            .collect();
        (targets, probes)
    }

    fn files(paths: &[&str]) -> ModuleTarget {
        ModuleTarget::Files(paths.iter().map(|path| (*path).to_string()).collect())
    }

    #[test]
    fn an_import_resolves_to_the_manifest_targets_files() {
        let (targets, probes) = fixture(
            &[
                (
                    "Package.swift",
                    "let package = Package(\n  name: \"App\",\n  targets: [\n    .target(name: \"B\", path: \"Sources/B\"),\n    .executableTarget(name: \"A\"),\n  ]\n)\n",
                ),
                ("Sources/A/main.swift", "import B\n"),
                ("Sources/B/B.swift", "public struct B {}\n"),
            ],
            "Sources/A/main.swift",
            &["B", "Foundation"],
        );
        assert_eq!(targets, [files(&["Sources/B/B.swift"]), ModuleTarget::External]);
        assert!(probes.contains("Package.swift"));
        assert!(probes.contains("Sources/B"));
    }

    #[test]
    fn without_a_manifest_every_import_is_external() {
        let (targets, probes) = fixture(&[("A.swift", "import Foundation\n")], "A.swift", &["Foundation"]);
        assert_eq!(targets, [ModuleTarget::External]);
        assert!(probes.contains("Package.swift"));
    }

    #[test]
    fn a_test_target_defaults_to_its_tests_directory() {
        let package = SwiftPackage::parse("targets: [.testTarget(name: \"AppTests\")]");
        assert_eq!(package.targets.get("AppTests").map(String::as_str), Some("Tests/AppTests"));
    }
}
