//! The import join of the languages whose module resolver maps an import to files: a name an
//! import binds is joined to the export of that name in the file the import resolved to.
//!
//! The binding stitch ([`crate::intel::xfile`]) does this for the languages with a
//! `SpecifierResolver`. Rust and Kotlin resolve an import to files only: the module resolver names
//! the files a `use` path or an `import` reaches and records them as the importer's file edges. This
//! join finishes the job with the per-file facts: each import the file binds (`ImportEdge`) is matched
//! to the files its specifier resolved to, and the export of the imported name there becomes the
//! definition of the import binding and of every use of it.
//!
//! [`bind`] is a pure function of the facts; [`ExportCache`] reads the exports of a target file from
//! the store once per stitch. A target file that exports no name of that import (a `pub use`
//! re-export, an enum variant, a module declared in a file of its own) binds nothing, and the use
//! stays unbound for the caller to grade by name.

use std::sync::Arc;

use ahash::AHashMap;

use crate::index::keys::EdgeKinds;
use crate::intel::model::{FileResolvedRefs, ImportEdge, ResolvedEdge};
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe};
use crate::intel::module_terraform::directory_join::{DeclaringFile, Join, JoinedEdge};
use crate::store::Store;

/// What the files of one stitch declare, each read from the store at most once.
#[derive(Debug, Default)]
pub(crate) struct ExportCache {
    files: AHashMap<String, Arc<DeclaringFile>>,
}

impl ExportCache {
    /// The exports of `path`, none for a file whose resolution facts cannot be read. Records `path` as
    /// a probe of the importer, so a change to the target re-stitches it.
    pub(crate) fn declaring(&mut self, store: &Store, probe: &mut Probe<'_>, path: &str) -> Arc<DeclaringFile> {
        probe.record(path);
        if let Some(known) = self.files.get(path) {
            return Arc::clone(known);
        }
        let exports = store
            .lookup(path)
            .and_then(|entry| store.read_resolved_by_hex(&entry.hash_hex).ok().flatten())
            .map(|refs| refs.exports)
            .unwrap_or_default();
        let file = Arc::new(DeclaringFile {
            path: path.to_string(),
            exports,
        });
        self.files.insert(path.to_string(), Arc::clone(&file));
        file
    }

    /// The edges binding the imports `refs` records for `importer` to the files `resolved` maps them
    /// to, see [`bind`]. Every target file read is a probe of the importer.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        resolved: &[ModuleImport],
        refs: &FileResolvedRefs,
    ) -> Join {
        let edges = bind(
            importer,
            &refs.imports,
            &refs.import_bound,
            resolved,
            &mut |path: &str| self.declaring(store, probe, path),
        );
        Join { edges, probed: false }
    }
}

/// The edges binding each import of `importer` that `resolved` maps to files to the export of its
/// imported name there: one edge from the import binding and one from every use of it (`uses`, the
/// importer's edges to its own import bindings). A glob, an import that binds no name and an import
/// of a module rather than an item bind nothing. Sorted and free of duplicates.
pub(crate) fn bind(
    importer: &str,
    imports: &[ImportEdge],
    uses: &[ResolvedEdge],
    resolved: &[ModuleImport],
    files_of: &mut dyn FnMut(&str) -> Arc<DeclaringFile>,
) -> Vec<JoinedEdge> {
    let mut edges = Vec::new();
    for import in imports.iter().filter(|import| !import.module_only) {
        let Some(name) = import.imported.as_deref() else {
            continue;
        };
        let mut definitions: Vec<(String, u32)> = Vec::new();
        for target in resolved
            .iter()
            .filter(|target| target.kind == EdgeKinds::IMPORT && target.specifier == import.specifier)
        {
            let ModuleTarget::Files(files) = &target.target else {
                continue;
            };
            for file in files.iter().filter(|file| file.as_str() != importer) {
                let file = files_of(file);
                definitions.extend(
                    file.exports
                        .iter()
                        .filter(|export| export.name == name)
                        .map(|export| (file.path.clone(), export.name_start)),
                );
            }
        }
        let use_starts = std::iter::once(import.local_start).chain(
            uses.iter()
                .filter(|edge| edge.def_start == import.local_start)
                .map(|edge| edge.use_start),
        );
        for use_start in use_starts {
            edges.extend(definitions.iter().map(|(def, def_start)| JoinedEdge {
                use_start,
                def: def.clone(),
                def_start: *def_start,
            }));
        }
    }
    edges.sort_unstable();
    edges.dedup();
    edges
}

#[cfg(test)]
#[path = "module_import_join_tests.rs"]
mod tests;

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "module_import_join_scan_tests.rs"]
mod scan_tests;

#[cfg(all(test, feature = "code-intel-php"))]
#[path = "module_php_scan_tests.rs"]
mod php_scan_tests;
