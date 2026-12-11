//! Shell `source` resolution.
//!
//! `source ./lib.sh` and `. ./lib.sh` with a literal path read the script at run time relative to
//! the working directory, which scripts commonly keep equal to their own directory. The path is
//! tried beside the importer first, then from the repository root; the first indexed file is the
//! target. A path under `/` or `~` is a file outside the repository and external; a path that
//! names no indexed file is unresolved. Every candidate is recorded as a probe.
//!
//! The scripts a file sources are also where the commands it leaves unbound are looked up: see
//! [`source_join`].

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join_normalized, parent_dir};

/// Resolves the `source` commands of shell scripts.
#[derive(Default)]
pub struct ShellSources {
    /// What each script reached by a `source` closure sources and defines, for the join.
    scripts: source_join::ScriptCache,
}

#[path = "module_shell_join.rs"]
pub(crate) mod source_join;

impl ShellSources {
    pub(crate) fn resolve(&mut self, probe: &mut Probe<'_>, importer: &str, imports: &[Import]) -> Vec<ModuleImport> {
        imports
            .iter()
            .filter_map(|import| {
                let path = import.module.as_deref()?;
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: path.to_string(),
                    target: resolve_path(probe, importer, path),
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }
}

fn resolve_path(probe: &mut Probe<'_>, importer: &str, path: &str) -> ModuleTarget {
    if path.starts_with(['/', '~']) {
        return ModuleTarget::External;
    }
    let beside = join_normalized(parent_dir(importer), path);
    let from_root = join_normalized("", path);
    for candidate in [beside, from_root].into_iter().flatten() {
        if probe.indexed(&candidate) {
            return ModuleTarget::Files(vec![candidate]);
        }
    }
    ModuleTarget::Unresolved
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ahash::AHashSet;

    use super::*;
    use crate::intel::resolver::ProbeSet;

    fn resolve(indexed: &[&str], importer: &str, paths: &[&str]) -> (Vec<ModuleTarget>, ProbeSet) {
        let files: AHashSet<String> = indexed.iter().map(|file| (*file).to_string()).collect();
        let lookup = |rel: &str| files.contains(rel);
        let imports: Vec<Import> = paths
            .iter()
            .map(|path| Import {
                module: Some((*path).to_string()),
                raw: format!("source {path}"),
                start_byte: 0,
                end_byte: 0,
            })
            .collect();
        let mut probes = ProbeSet::default();
        let targets = ShellSources::default()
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
    fn a_path_resolves_beside_the_importer_then_from_the_root() {
        let (targets, probes) = resolve(
            &["scripts/lib.sh", "scripts/util/x.sh", "common/env.sh"],
            "scripts/run.sh",
            &["./lib.sh", "util/x.sh", "common/env.sh", "../common/env.sh"],
        );
        assert_eq!(
            targets,
            [
                files("scripts/lib.sh"),
                files("scripts/util/x.sh"),
                files("common/env.sh"),
                files("common/env.sh"),
            ]
        );
        assert!(probes.contains("scripts/lib.sh"));
    }

    #[test]
    fn an_absolute_path_is_external_and_a_missing_file_is_unresolved() {
        let (targets, probes) = resolve(&[], "run.sh", &["/etc/profile", "~/.bashrc", "./gone.sh", "../out.sh"]);
        assert_eq!(
            targets,
            [
                ModuleTarget::External,
                ModuleTarget::External,
                ModuleTarget::Unresolved,
                ModuleTarget::Unresolved
            ]
        );
        assert!(probes.contains("gone.sh"));
    }
}
