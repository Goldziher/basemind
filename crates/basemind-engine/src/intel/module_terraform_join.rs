//! The module-directory join: Terraform references bound across the files of a module.
//!
//! A Terraform module is a directory, and its `.tf` and `.tofu` files share one scope: `var.x` in
//! `main.tf` names the `variable "x"` of `variables.tf`. The per-file pass records each file's
//! declarations as exports and the references it could not bind as
//! [`UnboundRef`](crate::intel::model::UnboundRef)s; this join binds the second to the first.
//!
//! - A reference binds to every export of the same name in the other files of its directory (a name
//!   declared twice binds to both). A directory is its own scope: no other directory is consulted.
//! - `module.m.o` binds to the `output "o"` of the files of the directory the `source` of
//!   `module "m"` names, wherever in the importer's directory the `module` block is written.
//! - Terragrunt `.hcl` files and `.tfvars` files are no part of a module, so they neither join nor
//!   are joined.
//!
//! [`bind`] is a pure function of the facts; [`TerraformModules::join`] reads them from the store
//! and records every directory it listed as a probe of the importer, so a file added to, changed in
//! or removed from one of them re-stitches the importer and its edges stay exact. The seam is
//! reusable: a Go package or a Bash `source` closure supplies its own sets of declaring files and
//! calls the same matching over its own qualified names.

use std::sync::Arc;

use super::{TerraformModules, is_module_file, source_dir};
use crate::extract::{FileMapL1, SymbolKind};
use crate::intel::model::{ExportEdge, FileResolvedRefs, UnboundRef};
use crate::intel::module_resolver::{Probe, parent_dir};
use crate::store::Store;

/// A file of a module directory and the names it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclaringFile {
    pub path: String,
    pub exports: Vec<ExportEdge>,
}

/// A `module "name"` block and the directory its `source` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleSource {
    pub name: String,
    pub dir: String,
}

/// One bound reference: the use at `use_start` of the importer resolves to the declaration at
/// `def_start` of `def`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct JoinedEdge {
    pub use_start: u32,
    pub def: String,
    pub def_start: u32,
}

/// What one importer's join produced.
#[derive(Debug, Default)]
pub(crate) struct Join {
    pub edges: Vec<JoinedEdge>,
    /// Whether the join consulted directories, which are recorded as probes whether or not an edge
    /// resulted: a declaration added later must re-stitch the importer.
    pub probed: bool,
}

/// The edges binding `unbound` (the references `importer` left unbound) to the declarations of
/// `siblings` (the files of its directory) and, for `module.m.o`, to the files `files_of` lists for
/// the directory of each `sources` entry named `m`. Sorted and free of duplicates.
pub(crate) fn bind(
    importer: &str,
    unbound: &[UnboundRef],
    siblings: &[DeclaringFile],
    sources: &[ModuleSource],
    files_of: &mut dyn FnMut(&str) -> Arc<Vec<DeclaringFile>>,
) -> Vec<JoinedEdge> {
    let mut edges = Vec::new();
    for reference in unbound {
        match reference.path.as_slice() {
            [root, module, output] if root == "module" => {
                let wanted = format!("output.{output}");
                for source in sources.iter().filter(|source| source.name == *module) {
                    declared(files_of(&source.dir).iter(), &wanted, None, reference.start, &mut edges);
                }
            }
            _ => declared(
                siblings.iter(),
                &reference.qualified_name(),
                Some(importer),
                reference.start,
                &mut edges,
            ),
        }
    }
    edges.sort_unstable();
    edges.dedup();
    edges
}

/// Add an edge for each export called `name` in `files`, leaving out the file `skip`.
pub(crate) fn declared<'a>(
    files: impl Iterator<Item = &'a DeclaringFile>,
    name: &str,
    skip: Option<&str>,
    use_start: u32,
    out: &mut Vec<JoinedEdge>,
) {
    for file in files.filter(|file| Some(file.path.as_str()) != skip) {
        out.extend(
            file.exports
                .iter()
                .filter(|export| export.name == name)
                .map(|export| JoinedEdge {
                    use_start,
                    def: file.path.clone(),
                    def_start: export.name_start,
                }),
        );
    }
}

/// The `module` blocks of `l1` as `(name, source)`: each import of a module source, named by the
/// `module` symbol whose block holds it.
pub(crate) fn module_blocks(l1: &FileMapL1) -> Vec<(&str, &str)> {
    l1.imports
        .iter()
        .filter_map(|import| {
            let source = import.module.as_deref()?;
            let block = l1
                .symbols
                .iter()
                .filter(|symbol| symbol.kind == SymbolKind::Module)
                .filter(|symbol| (symbol.start_byte..symbol.end_byte).contains(&import.start_byte))
                .find(|symbol| symbol.signature.as_deref().is_some_and(|sig| sig.starts_with("module")))?;
            Some((block.name.as_str(), source))
        })
        .collect()
}

impl TerraformModules {
    /// Bind the references `importer` left unbound (`refs`) across its module directory. Empty, and
    /// no directory probed, for a file that is no part of a module or left nothing unbound.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        refs: &FileResolvedRefs,
    ) -> Join {
        if refs.unbound.is_empty() || !is_module_file(importer) {
            return Join::default();
        }
        let dir = parent_dir(importer);
        let siblings = self.declarations(store, probe, dir);
        let needs_sources = refs
            .unbound
            .iter()
            .any(|reference| matches!(reference.path.as_slice(), [root, _, _] if root == "module"));
        let sources = if needs_sources {
            self.module_sources(store, probe, dir)
        } else {
            Arc::default()
        };
        let edges = bind(importer, &refs.unbound, &siblings, &sources, &mut |source_dir| {
            self.declarations(store, probe, source_dir)
        });
        Join { edges, probed: true }
    }

    /// What the files of `dir` declare. Records `dir` as a probe.
    fn declarations(&mut self, store: &Store, probe: &mut Probe<'_>, dir: &str) -> Arc<Vec<DeclaringFile>> {
        let files = self.indexed_files(probe, dir).to_vec();
        if let Some(known) = self.declarations.get(dir) {
            return Arc::clone(known);
        }
        let declared: Vec<DeclaringFile> = files
            .into_iter()
            .map(|path| {
                let exports = store
                    .lookup(&path)
                    .and_then(|entry| store.read_resolved_by_hex(&entry.hash_hex).ok().flatten())
                    .map(|refs| refs.exports)
                    .unwrap_or_default();
                DeclaringFile { path, exports }
            })
            .collect();
        let declared = Arc::new(declared);
        self.declarations.insert(dir.to_string(), Arc::clone(&declared));
        declared
    }

    /// The `module` blocks of the files of `dir` and the directories their sources name. Records
    /// `dir` as a probe.
    fn module_sources(&mut self, store: &Store, probe: &mut Probe<'_>, dir: &str) -> Arc<Vec<ModuleSource>> {
        let files = self.indexed_files(probe, dir).to_vec();
        if let Some(known) = self.module_sources.get(dir) {
            return Arc::clone(known);
        }
        let mut sources = Vec::new();
        for path in files {
            let Some(l1) = store
                .lookup(&path)
                .and_then(|entry| store.read_l1_by_hex(&entry.hash_hex).ok().flatten())
            else {
                continue;
            };
            for (name, source) in module_blocks(&l1) {
                if let Some(source_dir) = source_dir(&path, source) {
                    sources.push(ModuleSource {
                        name: name.to_string(),
                        dir: source_dir,
                    });
                }
            }
        }
        let sources = Arc::new(sources);
        self.module_sources.insert(dir.to_string(), Arc::clone(&sources));
        sources
    }
}

#[cfg(test)]
#[path = "module_terraform_join_tests.rs"]
mod tests;
