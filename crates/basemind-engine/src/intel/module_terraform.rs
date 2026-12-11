//! Terraform and HCL module resolution.
//!
//! A module block's `source = "./modules/net"` names a directory, and the module is every `.tf` and
//! `.tofu` file in it. The source is read relative to the importer's directory; only a relative
//! source reaches this resolver (the query records no registry, git or other remote source). A
//! directory with no indexed module file is unresolved; one that climbs out of the repository, or
//! names the repository root, is unresolved too. The directory is recorded as a probe, so a file
//! added to or removed from it re-stitches the importer.
//!
//! The same directory listings back the module-directory join ([`directory_join`]), which binds the
//! references a file left unbound to the declarations of its sibling files and of the modules its
//! `module` blocks name.

use std::sync::Arc;

use ahash::AHashMap;

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join, join_normalized, parent_dir};
use crate::intel::resolver_io;

/// Resolves the relative module sources of Terraform and HCL files. Caches module directory
/// listings.
#[derive(Default)]
pub struct TerraformModules {
    /// Module directory -> its indexed `.tf` and `.tofu` files.
    modules: AHashMap<String, Vec<String>>,
    /// Module directory -> what its files declare, for the join.
    declarations: AHashMap<String, Arc<Vec<directory_join::DeclaringFile>>>,
    /// Module directory -> the `module` blocks of its files and the directories they name.
    module_sources: AHashMap<String, Arc<Vec<directory_join::ModuleSource>>>,
}

#[path = "module_terraform_join.rs"]
pub(crate) mod directory_join;

impl TerraformModules {
    pub(crate) fn resolve(&mut self, probe: &mut Probe<'_>, importer: &str, imports: &[Import]) -> Vec<ModuleImport> {
        imports
            .iter()
            .filter_map(|import| {
                let source = import.module.as_deref()?;
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: source.to_string(),
                    target: self.resolve_source(probe, importer, source),
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }

    fn resolve_source(&mut self, probe: &mut Probe<'_>, importer: &str, source: &str) -> ModuleTarget {
        let Some(dir) = source_dir(importer, source) else {
            return ModuleTarget::Unresolved;
        };
        let files = self.indexed_files(probe, &dir);
        if files.is_empty() {
            ModuleTarget::Unresolved
        } else {
            ModuleTarget::Files(files.to_vec())
        }
    }

    /// The indexed `.tf` and `.tofu` files of `dir`, sorted. The directory is recorded as a probe on
    /// every call, whether or not the listing was cached, so adding or removing a file re-stitches
    /// whoever asked.
    fn indexed_files(&mut self, probe: &mut Probe<'_>, dir: &str) -> &[String] {
        probe.probes.insert_dir(dir);
        let (root, indexed) = (probe.root, probe.indexed);
        self.modules.entry(dir.to_string()).or_insert_with_key(|dir| {
            module_files(&root.join(dir))
                .into_iter()
                .map(|name| join(dir, &name))
                .filter(|file| indexed(file))
                .collect()
        })
    }
}

/// The directory a module block's relative `source` names, or `None` when it is empty, absolute, or
/// leaves the repository.
pub(crate) fn source_dir(importer: &str, source: &str) -> Option<String> {
    join_normalized(parent_dir(importer), source)
}

/// Whether `rel` is a file of a Terraform or OpenTofu module (not a Terragrunt `.hcl` file or a
/// `.tfvars` file).
pub(crate) fn is_module_file(rel: &str) -> bool {
    rel.ends_with(".tf") || rel.ends_with(".tofu")
}

/// The sorted names of the `.tf` and `.tofu` files of a directory.
fn module_files(dir: &std::path::Path) -> Vec<String> {
    let Ok(entries) = resolver_io::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_module_file(name))
        .collect();
    names.sort_unstable();
    names
}

#[cfg(test)]
mod tests {
    use ahash::AHashSet;

    use super::*;
    use crate::intel::resolver::ProbeSet;

    fn resolve(files: &[&str], importer: &str, sources: &[&str]) -> (Vec<ModuleTarget>, ProbeSet) {
        let dir = tempfile::tempdir().unwrap();
        for rel in files {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let indexed: AHashSet<String> = files.iter().map(|rel| (*rel).to_string()).collect();
        let lookup = |rel: &str| indexed.contains(rel);
        let imports: Vec<Import> = sources
            .iter()
            .map(|source| Import {
                module: Some((*source).to_string()),
                raw: format!("source = \"{source}\""),
                start_byte: 0,
                end_byte: 0,
            })
            .collect();
        let mut probes = ProbeSet::default();
        let targets = TerraformModules::default()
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

    #[test]
    fn a_relative_source_targets_every_module_file_of_the_directory() {
        let (targets, probes) = resolve(
            &[
                "infra/main.tf",
                "infra/modules/net/main.tf",
                "infra/modules/net/vars.tf",
                "infra/modules/net/README.md",
                "shared/db/main.tf",
            ],
            "infra/main.tf",
            &["./modules/net", "../shared/db"],
        );
        let files = |rels: &[&str]| ModuleTarget::Files(rels.iter().map(|rel| (*rel).to_string()).collect());
        assert_eq!(
            targets,
            [
                files(&["infra/modules/net/main.tf", "infra/modules/net/vars.tf"]),
                files(&["shared/db/main.tf"]),
            ]
        );
        assert!(probes.contains("infra/modules/net"));
    }

    #[test]
    fn a_missing_escaping_or_root_source_is_unresolved() {
        let (targets, probes) = resolve(&["main.tf"], "main.tf", &["./gone", "../../out", "./"]);
        assert_eq!(
            targets,
            vec![
                ModuleTarget::Unresolved,
                ModuleTarget::Unresolved,
                ModuleTarget::Unresolved
            ]
        );
        assert!(probes.contains("gone"));
    }
}
