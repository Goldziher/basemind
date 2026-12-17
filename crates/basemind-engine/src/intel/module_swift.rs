//! Swift `import Foo` resolution through the SwiftPM manifest.
//!
//! Swift names a module, not a file. The nearest `Package.swift` above the importer declares its
//! targets (`.target`, `.executableTarget`, `.testTarget`) with a name and an optional `path`; the
//! import resolves to every indexed `.swift` file under that directory (`Sources/<name>` by
//! default, or `Tests/<name>` for a test target), recursing into its subdirectories. A target `path`
//! is relative to the manifest's own directory, so a nested package's `Sources/B` is
//! `<package>/Sources/B`, not the repository root's. A module the manifest does not declare is a
//! system module or a package dependency, so it is external. Without a `Package.swift` every import
//! is external: no manifest, nothing to map a module name to.
//!
//! The manifest and the target directory are recorded as probes, so adding or removing a file under
//! it, or editing the manifest, re-stitches the importer.

use std::sync::Arc;

use ahash::AHashMap;

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::model::{FileResolvedRefs, UnboundRef};
use crate::intel::module_import_join::{ExportCache, files_of_import};
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join, join_normalized, parent_dir};
use crate::intel::module_terraform::directory_join::{DeclaringFile, Join, JoinedEdge, declared};
use crate::intel::resolver_io;
use crate::store::Store;

/// The manifest name every SwiftPM package declares its targets in.
const MANIFEST: &str = "Package.swift";

/// The import kinds that bring one declaration of a module into scope (`import struct Foo.Bar`).
const ITEM_KINDS: [&str; 8] = ["typealias", "struct", "class", "enum", "protocol", "let", "var", "func"];

/// An `import <kind> Module.Item` declaration: the module it reaches into and the one declaration
/// it binds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ItemImport<'a> {
    pub module: &'a str,
    pub item: &'a str,
}

/// The module and item of the import declaration `raw` when it names a single declaration, `None`
/// for `import Foo` and `import Foo.Sub`, which bind no name.
pub(crate) fn item_import(raw: &str) -> Option<ItemImport<'_>> {
    let mut words = raw.split_whitespace().skip_while(|word| *word != "import").skip(1);
    let kind = words.next()?;
    if !ITEM_KINDS.contains(&kind) {
        return None;
    }
    let path = words.next()?.trim_end_matches(';');
    let (module, rest) = path.split_once('.')?;
    let item = rest.rsplit('.').next()?;
    (!module.is_empty() && !item.is_empty()).then_some(ItemImport { module, item })
}

/// The edges binding each bare name of `unbound` (the uses of the importer no definition binds) to
/// its top-level declaration in `files`, the files of the modules the importer imports whole
/// (`import Foo`). A name declared once across them binds; a name declared in several is left
/// unbound, because Swift would need the types to pick one.
pub(crate) fn bind_module_wide(unbound: &[UnboundRef], files: &[Arc<DeclaringFile>]) -> Vec<JoinedEdge> {
    let mut edges = Vec::new();
    for reference in unbound {
        let [name] = reference.path.as_slice() else {
            continue;
        };
        let mut found = Vec::new();
        declared(
            files.iter().map(|file| file.as_ref()),
            name,
            None,
            reference.start,
            &mut found,
        );
        if let [edge] = found.as_slice() {
            edges.push(edge.clone());
        }
    }
    edges.sort_unstable();
    edges.dedup();
    edges
}

/// Resolves Swift `import` declarations through `Package.swift`.
#[derive(Debug, Default)]
pub struct SwiftPackages {
    /// Manifest path -> its targets by name; `None` when the manifest is missing or unreadable.
    packages: AHashMap<String, Option<SwiftPackage>>,
    /// What the files an item import reaches export, for [`Self::join`].
    exports: ExportCache,
}

/// A parsed `Package.swift`: each target's name and directory.
#[derive(Debug, Clone, Default)]
struct SwiftPackage {
    targets: AHashMap<String, String>,
}

impl SwiftPackages {
    /// Bind the names the item imports of `importer` (`refs`) bring in, and the uses of them, to the
    /// top-level declarations of the files `resolved` (what [`Self::resolve`] returned) maps them
    /// to, and the uses of a module-wide `import Foo` that name one declaration of the module.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        resolved: &[ModuleImport],
        refs: &FileResolvedRefs,
    ) -> Join {
        let mut join = self.exports.join(store, probe, importer, resolved, refs);
        let mut module_files: Vec<&String> = refs
            .imports
            .iter()
            .filter(|import| import.module_only)
            .flat_map(|import| files_of_import(resolved, &import.specifier))
            .filter(|file| file.as_str() != importer)
            .collect();
        module_files.sort_unstable();
        module_files.dedup();
        if !refs.unbound.is_empty() && !module_files.is_empty() {
            let declaring: Vec<_> = module_files
                .into_iter()
                .map(|file| self.exports.declaring(store, probe, file))
                .collect();
            join.edges.extend(bind_module_wide(&refs.unbound, &declaring));
            join.edges.sort_unstable();
            join.edges.dedup();
        }
        join
    }

    pub(crate) fn resolve(&mut self, probe: &mut Probe<'_>, importer: &str, imports: &[Import]) -> Vec<ModuleImport> {
        let package = self.package_of(probe, importer);
        imports
            .iter()
            .filter_map(|import| {
                let module = import.module.as_deref()?;
                let module = item_import(&import.raw).map_or(module, |item| item.module);
                let target = match package
                    .as_ref()
                    .and_then(|(manifest_dir, package)| package.targets.get(module).map(|dir| (manifest_dir, dir)))
                {
                    Some((manifest_dir, dir)) => target_files(probe, manifest_dir, dir),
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

    /// The nearest `Package.swift` above `importer` and its directory, parsed once per pass. The
    /// directory anchors the package's target directories: `Sources/B` of a nested package is
    /// `<package>/Sources/B`, not the repository root's.
    fn package_of(&mut self, probe: &mut Probe<'_>, importer: &str) -> Option<(String, SwiftPackage)> {
        let mut dir = parent_dir(importer);
        loop {
            let manifest = join(dir, MANIFEST);
            probe.record(&manifest);
            let parsed = match self.packages.get(&manifest) {
                Some(known) => known.clone(),
                None => {
                    let parsed =
                        resolver_io::read_to_string(&probe.root.join(&manifest), resolver_io::Coverage::Probed)
                            .ok()
                            .map(|text| SwiftPackage::parse(&text));
                    self.packages.insert(manifest.clone(), parsed.clone());
                    parsed
                }
            };
            if let Some(package) = parsed {
                return Some((dir.to_string(), package));
            }
            if dir.is_empty() {
                return None;
            }
            dir = parent_dir(dir);
        }
    }
}

/// The indexed files under the target directory `dir`, an ancestor directory of every declared
/// file of the target (SwiftPM target directories nest).
fn target_files(probe: &mut Probe<'_>, manifest_dir: &str, dir: &str) -> ModuleTarget {
    let Some(base) = root_dir(manifest_dir, dir) else {
        return ModuleTarget::Unresolved;
    };
    probe.probes.insert_dir(&base);
    let root = probe.root;
    let mut names = Vec::new();
    swift_files(root, &base, &mut names);
    let files: Vec<String> = names.into_iter().filter(|file| probe.indexed(file)).collect();
    if files.is_empty() {
        ModuleTarget::Unresolved
    } else {
        ModuleTarget::Files(files)
    }
}

/// A target directory as a repo-relative path: the manifest's directory joined to the target's own,
/// with `.`/`..` folded. `None` when it climbs out of the repository.
fn root_dir(manifest_dir: &str, dir: &str) -> Option<String> {
    let dir = dir.trim().trim_end_matches('/');
    if dir.is_empty() || dir == "." {
        return Some(manifest_dir.to_string());
    }
    join_normalized(manifest_dir, dir)
}

/// Every `.swift` file under `dir`, in path order, recursing into subdirectories.
fn swift_files(root: &std::path::Path, dir: &str, out: &mut Vec<String>) {
    let Ok(entries) = resolver_io::read_dir(&root.join(dir)) else {
        return;
    };
    let mut children: Vec<(String, bool)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            Some((name, is_dir))
        })
        .collect();
    children.sort_unstable();
    for (name, is_dir) in children {
        let rel = join(dir, &name);
        if is_dir {
            swift_files(root, &rel, out);
        } else if name.ends_with(".swift") {
            out.push(rel);
        }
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
            let dir = string_argument(body, "path").unwrap_or_else(|| default_dir(kind, &name));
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
            .filter(|(rel, _)| rel.ends_with(".swift") && !rel.ends_with("Package.swift"))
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
    fn a_nested_manifest_anchors_its_targets_and_the_listing_recurses() {
        let (targets, probes) = fixture(
            &[
                (
                    "packages/lib/Package.swift",
                    "let package = Package(name: \"Lib\", targets: [.target(name: \"B\")])\n",
                ),
                ("packages/lib/Sources/A/main.swift", "import B\n"),
                ("packages/lib/Sources/B/B.swift", "public struct B {}\n"),
                ("packages/lib/Sources/B/Sub/Deep.swift", "public struct Deep {}\n"),
                ("Sources/B/Root.swift", "public struct Root {}\n"),
            ],
            "packages/lib/Sources/A/main.swift",
            &["B"],
        );
        assert_eq!(
            targets,
            [files(&[
                "packages/lib/Sources/B/B.swift",
                "packages/lib/Sources/B/Sub/Deep.swift"
            ])],
            "the package's own Sources/B, every file under it, and not the root's same-named target"
        );
        assert!(probes.contains("packages/lib/Package.swift"));
        assert!(probes.contains("packages/lib/Sources/B"));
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
        assert_eq!(
            package.targets.get("AppTests").map(String::as_str),
            Some("Tests/AppTests")
        );
    }

    #[test]
    fn an_item_import_names_its_module_and_the_declaration_it_binds() {
        assert_eq!(
            item_import("import struct Foo.Bar"),
            Some(ItemImport {
                module: "Foo",
                item: "Bar"
            })
        );
        assert_eq!(
            item_import("@testable import func Foo.Sub.helper;"),
            Some(ItemImport {
                module: "Foo",
                item: "helper"
            })
        );
    }

    #[test]
    fn a_module_import_binds_no_item() {
        assert_eq!(item_import("import Foo"), None);
        assert_eq!(item_import("import Foo.Sub"), None);
        assert_eq!(item_import("import struct Foo"), None);
    }

    #[test]
    fn an_item_import_resolves_through_its_module() {
        let manifest = "let package = Package(name: \"P\", targets: [.target(name: \"B\")])\n";
        let dir = tempfile::tempdir().unwrap();
        for (rel, body) in [
            ("Package.swift", manifest),
            ("Sources/A/main.swift", "import struct B.Thing\n"),
            ("Sources/B/B.swift", "public struct Thing {}\n"),
        ] {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let indexed: AHashSet<String> = ["Sources/A/main.swift", "Sources/B/B.swift"]
            .iter()
            .map(|rel| rel.to_string())
            .collect();
        let mut probes = ProbeSet::default();
        let lookup = |rel: &str| indexed.contains(rel);
        let imports = [Import {
            module: Some("B.Thing".to_string()),
            raw: "import struct B.Thing".to_string(),
            start_byte: 0,
            end_byte: 0,
        }];
        let resolved = SwiftPackages::default().resolve(
            &mut Probe {
                root: dir.path(),
                probes: &mut probes,
                indexed: &lookup,
            },
            "Sources/A/main.swift",
            &imports,
        );
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].specifier, "B");
        assert_eq!(resolved[0].target, files(&["Sources/B/B.swift"]));
    }

    fn declaring(path: &str, names: &[(&str, u32)]) -> Arc<DeclaringFile> {
        Arc::new(DeclaringFile {
            path: path.to_string(),
            exports: names
                .iter()
                .map(|(name, name_start)| crate::intel::model::ExportEdge {
                    name: (*name).to_string(),
                    name_start: *name_start,
                })
                .collect(),
        })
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
        let files = [
            declaring("A.swift", &[("Widget", 7)]),
            declaring("B.swift", &[("Gadget", 9)]),
        ];
        let edges = bind_module_wide(&[unbound("Gadget", 40), unbound("Missing", 60)], &files);
        assert_eq!(
            edges,
            [JoinedEdge {
                use_start: 40,
                def: "B.swift".to_string(),
                def_start: 9
            }]
        );
    }

    #[test]
    fn a_name_declared_in_two_files_of_the_modules_binds_to_neither() {
        let files = [
            declaring("A.swift", &[("Widget", 7)]),
            declaring("B.swift", &[("Widget", 9)]),
        ];
        assert!(bind_module_wide(&[unbound("Widget", 40)], &files).is_empty());
    }

    #[test]
    fn a_qualified_path_is_no_bare_name() {
        let files = [declaring("A.swift", &[("Widget", 7)])];
        let reference = UnboundRef {
            path: vec!["Core".to_string(), "Widget".to_string()],
            start: 1,
            end: 2,
        };
        assert!(bind_module_wide(&[reference], &files).is_empty());
    }
}
