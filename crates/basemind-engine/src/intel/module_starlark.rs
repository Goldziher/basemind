//! Starlark `load()` resolution.
//!
//! A `load("//pkg:file.bzl", "sym")` names a file by Bazel label: `//pkg:file.bzl` is
//! `pkg/file.bzl` under the repository root, `:file.bzl` is a file beside the importer, and `//:f.bzl`
//! is a file at the root. A label into another repository (`@rules_python//...`, `@@repo//...`) is
//! external; `@//pkg:f.bzl` names the main repository and reads as `//pkg:f.bzl`, and so does
//! `@name//pkg:f.bzl` when `name` is the repository's own name (a `WORKSPACE` `workspace(name = ...)`,
//! a `MODULE.bazel` `module(name = ...)` or `repo_name`, or the name of the repository directory, with
//! `-` and `_` alike), as in a library that loads its own files through its published label. A label
//! whose file is not indexed is unresolved. The candidate is recorded as a probe.
//!
//! The same labels name the files the symbols of a `load()` bind in
//! ([`StarlarkLabels`], the specifier resolver of the binding stitch).

use std::path::Path;
use std::sync::OnceLock;

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join, parent_dir};
#[cfg(feature = "code-intel-stack")]
use crate::intel::{model::ImportEdge, resolver::ProbeSet};
#[cfg(feature = "code-intel-stack")]
use crate::path::RelPath;

/// The files that name the repository, consulted for its own name.
const NAME_FILES: [&str; 3] = ["WORKSPACE", "WORKSPACE.bazel", "MODULE.bazel"];

/// Resolves the `load()` statements of Starlark files.
#[derive(Default)]
pub struct StarlarkLoads {
    own_names: OnceLock<Vec<String>>,
}

impl StarlarkLoads {
    pub(crate) fn resolve(&mut self, probe: &mut Probe<'_>, importer: &str, imports: &[Import]) -> Vec<ModuleImport> {
        for file in NAME_FILES {
            probe.record(file);
        }
        let own = self.own_names.get_or_init(|| own_names(probe.root));
        imports
            .iter()
            .filter_map(|import| {
                let label = import.module.as_deref()?;
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: label.to_string(),
                    target: resolve_label(probe, importer, label, own),
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }
}

/// Resolves the label of a loaded symbol to the file the symbol is defined in.
#[cfg(feature = "code-intel-stack")]
#[derive(Default)]
pub struct StarlarkLabels {
    own_names: OnceLock<Vec<String>>,
}

#[cfg(feature = "code-intel-stack")]
impl StarlarkLabels {
    /// The file `import`'s label names, recorded as a probe whether or not it is indexed; `None`
    /// for a label of another repository or one that names no file.
    pub(crate) fn resolve(
        &self,
        root: &Path,
        importer: &str,
        import: &ImportEdge,
        probes: &mut ProbeSet,
    ) -> Option<RelPath> {
        for file in NAME_FILES {
            probes.insert_rel(&RelPath::from(file));
        }
        let own = self.own_names.get_or_init(|| own_names(root));
        let rel = RelPath::from(main_repository_file(importer, &import.specifier, own)?.as_str());
        probes.insert_rel(&rel);
        Some(rel)
    }
}

fn resolve_label(probe: &mut Probe<'_>, importer: &str, label: &str, own: &[String]) -> ModuleTarget {
    let Some(file) = main_repository_file(importer, label, own) else {
        return if is_external(label) {
            ModuleTarget::External
        } else {
            ModuleTarget::Unresolved
        };
    };
    if probe.indexed(&file) {
        ModuleTarget::Files(vec![file])
    } else {
        ModuleTarget::Unresolved
    }
}

/// Whether `label` names another repository (`@rules_python//...`; `@//...` is the main one).
fn is_external(label: &str) -> bool {
    label.starts_with('@') && !label.starts_with("@//")
}

/// The repo-relative path the label `label` of `importer` names in the main repository, `None` for a
/// label of another repository or one that names no file. `own` holds the normalised names the main
/// repository goes by (see [`own_names`]); `@name//pkg:f.bzl` of one of them is `//pkg:f.bzl`. The file
/// may not be indexed.
pub(crate) fn main_repository_file(importer: &str, label: &str, own: &[String]) -> Option<String> {
    let Some(external) = label.strip_prefix('@') else {
        return label_file(importer, label);
    };
    let (repository, rest) = external.trim_start_matches('@').split_once("//")?;
    let is_main = repository.is_empty() || own.contains(&normalise(repository));
    is_main.then(|| label_file(importer, &format!("//{rest}"))).flatten()
}

/// A repository name with `-` and `_` alike, so `bazel-skylib` and `bazel_skylib` are one name.
fn normalise(name: &str) -> String {
    name.replace('-', "_")
}

/// The normalised names the repository at `root` goes by: those its `WORKSPACE` and `MODULE.bazel`
/// declare and the name of its directory.
pub(crate) fn own_names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = NAME_FILES
        .iter()
        .filter_map(|file| std::fs::read_to_string(root.join(file)).ok())
        .flat_map(|text| {
            [("workspace", "name"), ("module", "name"), ("module", "repo_name")]
                .into_iter()
                .filter_map(|(call, key)| declared_string(&text, call, key))
                .collect::<Vec<_>>()
        })
        .collect();
    names.extend(root.file_name().and_then(|name| name.to_str()).map(str::to_string));
    names.iter_mut().for_each(|name| *name = normalise(name));
    names.retain(|name| !name.is_empty());
    names.sort_unstable();
    names.dedup();
    names
}

/// The string `key = "value"` of the first call `call(...)` in `text`.
fn declared_string(text: &str, call: &str, key: &str) -> Option<String> {
    let args = text.match_indices(call).find_map(|(at, _)| {
        let before = text[..at].chars().next_back();
        let rest = text[at + call.len()..].trim_start().strip_prefix('(')?;
        before
            .is_none_or(|c| !is_word(c))
            .then(|| rest.split_once(')').map_or(rest, |(args, _)| args))
    })?;
    args.match_indices(key).find_map(|(at, _)| {
        let before = args[..at].chars().next_back();
        let value = args[at + key.len()..].trim_start().strip_prefix('=')?.trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let value = &value[1..];
        before
            .is_none_or(|c| !is_word(c))
            .then(|| value.split_once(quote).map(|(text, _)| text.to_string()))
            .flatten()
    })
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The repo-relative path a label names, `None` for a label that names no file.
fn label_file(importer: &str, label: &str) -> Option<String> {
    let (package, name) = match label.strip_prefix("//") {
        Some(rest) => match rest.split_once(':') {
            Some((package, name)) => (package, name),
            None => (rest, rest.rsplit('/').next().unwrap_or_default()),
        },
        None => (parent_dir(importer), label.strip_prefix(':').unwrap_or(label)),
    };
    (!name.is_empty() && !name.split('/').any(|part| part == "..")).then(|| join(package, name))
}

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "module_starlark_load_tests.rs"]
mod load_tests;

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ahash::AHashSet;

    use super::*;
    use crate::intel::resolver::ProbeSet;

    fn resolve(indexed: &[&str], importer: &str, labels: &[&str]) -> (Vec<ModuleTarget>, ProbeSet) {
        let files: AHashSet<String> = indexed.iter().map(|file| file.to_string()).collect();
        let lookup = |rel: &str| files.contains(rel);
        let imports: Vec<Import> = labels
            .iter()
            .map(|label| Import {
                module: Some(label.to_string()),
                raw: format!("load(\"{label}\")"),
                start_byte: 0,
                end_byte: 0,
            })
            .collect();
        let mut probes = ProbeSet::default();
        let targets = StarlarkLoads::default()
            .resolve(
                &mut Probe {
                    root: Path::new("."),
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

    fn files(path: &str) -> ModuleTarget {
        ModuleTarget::Files(vec![path.to_string()])
    }

    #[test]
    fn absolute_and_relative_labels_resolve_to_indexed_files() {
        let indexed = ["tools/defs.bzl", "defs.bzl", "pkg/local.bzl", "pkg/sub/deep.bzl"];
        let (targets, probes) = resolve(
            &indexed,
            "pkg/BUILD",
            &[
                "//tools:defs.bzl",
                "//:defs.bzl",
                ":local.bzl",
                "//pkg/sub:deep.bzl",
                "local.bzl",
            ],
        );
        assert_eq!(
            targets,
            [
                files("tools/defs.bzl"),
                files("defs.bzl"),
                files("pkg/local.bzl"),
                files("pkg/sub/deep.bzl"),
                files("pkg/local.bzl"),
            ]
        );
        assert!(probes.contains("tools/defs.bzl"));
    }

    #[test]
    fn the_main_repository_label_reads_as_an_absolute_one() {
        let (targets, _) = resolve(&["tools/defs.bzl"], "BUILD", &["@//tools:defs.bzl"]);
        assert_eq!(targets, [files("tools/defs.bzl")]);
    }

    #[test]
    fn other_repositories_are_external_and_a_missing_file_is_unresolved() {
        let (targets, probes) = resolve(
            &[],
            "pkg/BUILD",
            &[
                "@rules_python//python:defs.bzl",
                "@@bazel_tools//tools:x.bzl",
                "//tools:gone.bzl",
                "//x:../y.bzl",
            ],
        );
        assert_eq!(
            targets,
            [
                ModuleTarget::External,
                ModuleTarget::External,
                ModuleTarget::Unresolved,
                ModuleTarget::Unresolved
            ]
        );
        assert!(probes.contains("tools/gone.bzl"));
    }

    fn resolve_in(root: &Path, indexed: &[&str], importer: &str, label: &str) -> ModuleTarget {
        let files: AHashSet<String> = indexed.iter().map(|file| file.to_string()).collect();
        let lookup = |rel: &str| files.contains(rel);
        let imports = [Import {
            module: Some(label.to_string()),
            raw: String::new(),
            start_byte: 0,
            end_byte: 0,
        }];
        let mut probes = ProbeSet::default();
        let mut probe = Probe {
            root,
            indexed: &lookup,
            probes: &mut probes,
        };
        StarlarkLoads::default()
            .resolve(&mut probe, importer, &imports)
            .remove(0)
            .target
    }

    #[test]
    fn a_repository_loads_its_own_files_through_its_own_name() {
        let declarations = [
            ("WORKSPACE", "workspace(name = \"bazel_skylib\")\n"),
            (
                "MODULE.bazel",
                "module(\n    name = \"bazel_skylib\",\n    version = \"1\",\n)\n",
            ),
            (
                "MODULE.bazel",
                "module(name = \"skylib\", repo_name = 'bazel_skylib')\n",
            ),
        ];
        for (file, text) in declarations {
            let dir = tempfile::tempdir().expect("tempdir");
            std::fs::write(dir.path().join(file), text).expect("write");
            let target = resolve_in(
                dir.path(),
                &["lib/paths.bzl"],
                "rules/BUILD",
                "@bazel_skylib//lib:paths.bzl",
            );
            assert_eq!(target, files("lib/paths.bzl"), "{text}");
            let other = resolve_in(
                dir.path(),
                &["lib/paths.bzl"],
                "rules/BUILD",
                "@rules_cc//lib:paths.bzl",
            );
            assert_eq!(other, ModuleTarget::External, "{text}");
        }
    }

    #[test]
    fn the_directory_name_is_a_name_of_the_repository() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("bazel-skylib");
        std::fs::create_dir(&root).expect("mkdir");
        let target = resolve_in(&root, &["lib/paths.bzl"], "BUILD", "@@bazel_skylib//lib:paths.bzl");
        assert_eq!(target, files("lib/paths.bzl"));
    }

    #[test]
    fn a_name_that_only_contains_the_declared_one_is_another_repository() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("WORKSPACE"), "workspace(name = \"skylib\")\n").expect("write");
        let target = resolve_in(dir.path(), &["lib/paths.bzl"], "BUILD", "@bazel_skylib//lib:paths.bzl");
        assert_eq!(target, ModuleTarget::External);
    }

    #[test]
    fn declared_names_are_read_from_the_call_and_not_from_look_alike_keys() {
        assert_eq!(
            declared_string(
                "x = my_workspace(name = \"a\")\nworkspace(name = \"b\")",
                "workspace",
                "name"
            ),
            Some("b".to_string())
        );
        assert_eq!(
            declared_string("module(repo_name = \"r\", name = \"n\")", "module", "name"),
            Some("n".to_string())
        );
        assert_eq!(declared_string("module(version = \"1\")", "module", "name"), None);
    }
}
