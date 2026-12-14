//! Solidity `import` resolution: relative paths, then the project's remappings, then its library
//! directories.
//!
//! `import "./Token.sol";` and `import "../lib/Math.sol";` name a file relative to the importer and
//! never leave the repository: one no indexed file matches is unresolved. Every other path is
//! resolved the way `solc` and its toolchains do:
//!
//! 1. A remapping (`prefix=target`, optionally scoped as `context:prefix=target`) of the nearest
//!    project replaces the longest matching prefix. A remapped path no indexed file holds is a
//!    dependency outside the index, so it is external.
//! 2. The path itself, relative to the project directory (Foundry and Hardhat both accept
//!    `contracts/Token.sol`).
//! 3. A library directory of the project (`libs` of `foundry.toml`, `lib` and `node_modules` by
//!    default), directly and through Foundry's `<library>/src/` layout (`forge-std/Test.sol` is
//!    `lib/forge-std/src/Test.sol`).
//! 4. `node_modules` of the importer's directory and each ancestor, the Hardhat and npm layout.
//!
//! A path none of these places is a package that is not indexed, so it is external, as is a URL.
//!
//! The project is the nearest ancestor directory of the importer holding a `remappings.txt` or a
//! `foundry.toml`; its remappings are those of `remappings.txt` followed by `remappings` of the
//! `default` profile of `foundry.toml`. With neither, the repository root is the project. Every
//! manifest and candidate file consulted is recorded as a probe, so changing a remapping
//! re-stitches the importers it governs.

use ahash::AHashMap;

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join, join_normalized, parent_dir};
use crate::intel::resolver_io::{self, Coverage};

/// The remapping list `solc` tools read.
const REMAPPINGS_FILE: &str = "remappings.txt";

/// The Foundry configuration.
const FOUNDRY_FILE: &str = "foundry.toml";

/// Library directories searched when `foundry.toml` names none.
const DEFAULT_LIBS: [&str; 2] = ["lib", "node_modules"];

/// The npm dependency directory of the Hardhat layout.
const NODE_MODULES: &str = "node_modules";

/// The directory Foundry libraries keep their sources in.
const LIBRARY_SOURCES: &str = "src";

/// Resolves the `import` directives of `.sol` files.
#[derive(Debug, Default)]
pub struct SolidityImports {
    /// Project directory -> its configuration, parsed once per pass.
    projects: AHashMap<String, Project>,
}

/// One `[context:]prefix=target` remapping.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Remapping {
    context: String,
    prefix: String,
    target: String,
}

/// A directory's remappings and library directories.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Project {
    dir: String,
    remappings: Vec<Remapping>,
    libs: Vec<String>,
}

impl SolidityImports {
    pub(crate) fn resolve(&mut self, probe: &mut Probe<'_>, importer: &str, imports: &[Import]) -> Vec<ModuleImport> {
        let project = self.project_of(probe, importer);
        imports
            .iter()
            .filter_map(|import| {
                let specifier = unquote(import.module.as_deref()?);
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: specifier.to_string(),
                    target: resolve_specifier(probe, &project, importer, specifier),
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }

    /// The project governing `importer`: the nearest ancestor directory with a manifest, else the
    /// repository root with the default libraries.
    fn project_of(&mut self, probe: &mut Probe<'_>, importer: &str) -> Project {
        let mut dir = parent_dir(importer);
        loop {
            if let Some(known) = self.projects.get(dir) {
                probe.record(&join(dir, REMAPPINGS_FILE));
                probe.record(&join(dir, FOUNDRY_FILE));
                return known.clone();
            }
            if let Some(project) = read_project(probe, dir) {
                self.projects.insert(dir.to_string(), project.clone());
                return project;
            }
            if dir.is_empty() {
                return Project::root();
            }
            dir = parent_dir(dir);
        }
    }
}

/// The path inside the quotes of an import's string literal.
fn unquote(literal: &str) -> &str {
    literal.trim().trim_matches(|c| c == '"' || c == '\'')
}

fn resolve_specifier(probe: &mut Probe<'_>, project: &Project, importer: &str, specifier: &str) -> ModuleTarget {
    if specifier.is_empty() {
        return ModuleTarget::Unresolved;
    }
    if specifier.starts_with("./") || specifier.starts_with("../") {
        return join_normalized(parent_dir(importer), specifier)
            .filter(|candidate| probe.indexed(candidate))
            .map_or(ModuleTarget::Unresolved, |candidate| {
                ModuleTarget::Files(vec![candidate])
            });
    }
    if specifier.starts_with('/') || specifier.contains("://") {
        return ModuleTarget::External;
    }
    if let Some(remapped) = remapped_path(project, importer, specifier) {
        let hit = join_normalized(&project.dir, &remapped).filter(|candidate| probe.indexed(candidate));
        return hit.map_or(ModuleTarget::External, |candidate| ModuleTarget::Files(vec![candidate]));
    }
    first_indexed(probe, project, importer, specifier)
        .map_or(ModuleTarget::External, |candidate| ModuleTarget::Files(vec![candidate]))
}

/// `specifier` with the longest matching remapping applied, when one governs the importer.
fn remapped_path(project: &Project, importer: &str, specifier: &str) -> Option<String> {
    let within_project = importer
        .strip_prefix(project.dir.as_str())
        .map_or(importer, |rest| rest.trim_start_matches('/'));
    project
        .remappings
        .iter()
        .find(|remapping| {
            specifier.starts_with(remapping.prefix.as_str())
                && (remapping.context.is_empty() || within_project.starts_with(remapping.context.as_str()))
        })
        .map(|remapping| format!("{}{}", remapping.target, &specifier[remapping.prefix.len()..]))
}

/// The first indexed file `specifier` names under the project directory, its libraries or a
/// `node_modules` directory above the importer.
fn first_indexed(probe: &mut Probe<'_>, project: &Project, importer: &str, specifier: &str) -> Option<String> {
    let mut candidates = vec![join(&project.dir, specifier)];
    let (package, rest) = specifier.split_once('/').unwrap_or((specifier, ""));
    for lib in &project.libs {
        let base = join(&project.dir, lib);
        candidates.push(join(&base, specifier));
        if !rest.is_empty() {
            candidates.push(join(&join(&join(&base, package), LIBRARY_SOURCES), rest));
        }
    }
    let mut dir = parent_dir(importer);
    loop {
        candidates.push(join(&join(dir, NODE_MODULES), specifier));
        if dir.is_empty() {
            break;
        }
        dir = parent_dir(dir);
    }
    candidates.into_iter().find(|candidate| probe.indexed(candidate))
}

impl Project {
    /// The repository root with no remappings and the default libraries.
    fn root() -> Self {
        Self {
            dir: String::new(),
            remappings: Vec::new(),
            libs: DEFAULT_LIBS.iter().map(|lib| (*lib).to_string()).collect(),
        }
    }
}

/// The project configured in `dir`, or `None` when it holds neither manifest.
fn read_project(probe: &mut Probe<'_>, dir: &str) -> Option<Project> {
    let remappings_txt = read_manifest(probe, &join(dir, REMAPPINGS_FILE));
    let foundry = read_manifest(probe, &join(dir, FOUNDRY_FILE));
    if remappings_txt.is_none() && foundry.is_none() {
        return None;
    }
    let mut remappings = remappings_txt.as_deref().map(parse_remappings).unwrap_or_default();
    let mut libs = Vec::new();
    if let Some(text) = foundry.as_deref() {
        let profile = parse_foundry(text);
        remappings.extend(profile.remappings);
        libs = profile.libs;
    }
    if libs.is_empty() {
        libs = Project::root().libs;
    }
    remappings.sort_by(|a, b| {
        b.prefix
            .len()
            .cmp(&a.prefix.len())
            .then(b.context.len().cmp(&a.context.len()))
            .then_with(|| a.prefix.cmp(&b.prefix))
    });
    remappings.dedup_by(|a, b| a.context == b.context && a.prefix == b.prefix);
    Some(Project {
        dir: dir.to_string(),
        remappings,
        libs,
    })
}

/// A manifest's text, recording it as a probe whether or not it exists.
fn read_manifest(probe: &mut Probe<'_>, rel: &str) -> Option<String> {
    probe.record(rel);
    resolver_io::read_to_string(&probe.root.join(rel), Coverage::Probed).ok()
}

/// The remappings of a `remappings.txt`: one per line, `#` comments and blank lines skipped.
fn parse_remappings(text: &str) -> Vec<Remapping> {
    text.lines().filter_map(parse_remapping).collect()
}

fn parse_remapping(line: &str) -> Option<Remapping> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (left, target) = line.split_once('=')?;
    let (context, prefix) = left.split_once(':').unwrap_or(("", left));
    if prefix.is_empty() {
        return None;
    }
    Some(Remapping {
        context: context.trim().to_string(),
        prefix: prefix.trim().to_string(),
        target: target.trim().to_string(),
    })
}

/// What `foundry.toml`'s `default` profile contributes.
#[derive(Default)]
struct FoundryProfile {
    remappings: Vec<Remapping>,
    libs: Vec<String>,
}

fn parse_foundry(text: &str) -> FoundryProfile {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return FoundryProfile::default();
    };
    let Some(profile) = value.get("profile").and_then(|profiles| profiles.get("default")) else {
        return FoundryProfile::default();
    };
    let strings = |key: &str| -> Vec<String> {
        profile
            .get(key)
            .and_then(toml::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    FoundryProfile {
        remappings: strings("remappings")
            .iter()
            .filter_map(|line| parse_remapping(line))
            .collect(),
        libs: strings("libs"),
    }
}

#[cfg(test)]
#[path = "module_solidity_tests.rs"]
mod tests;
