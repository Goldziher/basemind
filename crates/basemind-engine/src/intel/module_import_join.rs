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
//! the store once per stitch. A target file that exports no name of that import is asked where it
//! forwards the name ([`Lookup::forwarded`]: a Rust `pub use` re-export or glob), and the join
//! follows the chain to the definition. A name no file in the chain exports (an enum variant, a
//! module declared in a file of its own) binds nothing, and the use stays unbound for the caller to
//! grade by name.

use std::sync::Arc;

use ahash::{AHashMap, AHashSet};

use crate::index::keys::EdgeKinds;
use crate::intel::model::{FileResolvedRefs, ImportEdge, ResolvedEdge, UnboundRef};
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe};
use crate::intel::module_terraform::directory_join::{DeclaringFile, Join, JoinedEdge, declared};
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

    /// [`Self::join`] plus the module-wide join: the uses of `importer` no definition binds
    /// (`refs.unbound`) bind to the declaration of that name in the files of the modules `importer`
    /// imports whole (a Swift `import Foo`, a C# `using Ns;`, a Scala `import a.b._`, a Kotlin
    /// `import a.b.*`), see [`bind_module_wide`].
    pub(crate) fn join_with_modules(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        resolved: &[ModuleImport],
        refs: &FileResolvedRefs,
    ) -> Join {
        let mut join = self.join(store, probe, importer, resolved, refs);
        join.edges
            .extend(self.module_wide(store, probe, importer, resolved, refs));
        join.edges.sort_unstable();
        join.edges.dedup();
        join
    }

    /// The edges of the module-wide join alone: the unbound uses of `importer` bound to the one
    /// top-level declaration of their name in the files of the modules it imports whole (a glob
    /// `use a::b::*;` of Rust included). Every file read is a probe of the importer.
    pub(crate) fn module_wide(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        resolved: &[ModuleImport],
        refs: &FileResolvedRefs,
    ) -> Vec<JoinedEdge> {
        let mut module_files: Vec<&String> = refs
            .imports
            .iter()
            .filter(|import| import.module_only && import.imported.is_none())
            .flat_map(|import| files_of_import(resolved, &import.specifier))
            .filter(|file| file.as_str() != importer)
            .collect();
        module_files.sort_unstable();
        module_files.dedup();
        if refs.unbound.is_empty() || module_files.is_empty() {
            return Vec::new();
        }
        let declaring: Vec<_> = module_files
            .into_iter()
            .map(|file| self.declaring(store, probe, file))
            .collect();
        bind_module_wide(&refs.unbound, &declaring)
    }
}

/// The edges binding each bare name of `unbound` (the uses of the importer no definition binds) to
/// its top-level declaration in `files`, the files of the modules the importer imports whole. A name
/// declared once across them binds; a name declared in several, or in none, is left unbound, because
/// the join cannot pick one and never guesses.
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

/// Where the join looks a file up: what it exports and, when the name is no export, what it forwards.
pub(crate) trait Lookup {
    /// The exports of `path`.
    fn declaring(&mut self, path: &str) -> Arc<DeclaringFile>;

    /// The `(file, name)` pairs `path` forwards a name `name` it does not export to: the target of
    /// a re-export (`pub use a::name`, `pub use a::other as name`) or of a glob re-export
    /// (`pub use a::*`). A language without re-exports forwards nothing.
    fn forwarded(&mut self, _path: &str, _name: &str) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// A [`Lookup`] over a function: a language that follows no re-export.
struct Exports<'a>(&'a mut dyn FnMut(&str) -> Arc<DeclaringFile>);

impl Lookup for Exports<'_> {
    fn declaring(&mut self, path: &str) -> Arc<DeclaringFile> {
        (self.0)(path)
    }
}

/// How many re-exports a name is followed through before the join gives up.
const MAX_REEXPORT_HOPS: usize = 8;

/// The files `resolved` maps the import of `specifier` to.
pub(crate) fn files_of_import<'a>(
    resolved: &'a [ModuleImport],
    specifier: &'a str,
) -> impl Iterator<Item = &'a String> + 'a {
    resolved
        .iter()
        .filter(move |target| target.kind == EdgeKinds::IMPORT && target.specifier == specifier)
        .filter_map(|target| match &target.target {
            ModuleTarget::Files(files) => Some(files),
            _ => None,
        })
        .flatten()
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
    bind_following(importer, imports, uses, resolved, &mut Exports(files_of))
}

/// [`bind`] over a [`Lookup`]: a target file that does not export the imported name hands the name
/// on to the files it re-exports it from, up to [`MAX_REEXPORT_HOPS`] hops, so an import through a
/// facade binds to the definition behind it.
pub(crate) fn bind_following(
    importer: &str,
    imports: &[ImportEdge],
    uses: &[ResolvedEdge],
    resolved: &[ModuleImport],
    lookup: &mut dyn Lookup,
) -> Vec<JoinedEdge> {
    let mut edges = Vec::new();
    for import in imports.iter().filter(|import| !import.module_only) {
        let Some(name) = import.imported.as_deref() else {
            continue;
        };
        let mut definitions: Vec<(String, u32)> = Vec::new();
        for file in files_of_import(resolved, &import.specifier).filter(|file| file.as_str() != importer) {
            let mut seen = AHashSet::new();
            definitions_of(lookup, file, name, MAX_REEXPORT_HOPS, &mut seen, &mut definitions);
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

/// The definitions of `name` in `file`: its export of that name, else those of the files it
/// forwards the name to. `seen` breaks a cycle of re-exports.
fn definitions_of(
    lookup: &mut dyn Lookup,
    file: &str,
    name: &str,
    hops: usize,
    seen: &mut AHashSet<(String, String)>,
    out: &mut Vec<(String, u32)>,
) {
    if !seen.insert((file.to_string(), name.to_string())) {
        return;
    }
    let declaring = lookup.declaring(file);
    let before = out.len();
    out.extend(
        declaring
            .exports
            .iter()
            .filter(|export| export.name == name)
            .map(|export| (declaring.path.clone(), export.name_start)),
    );
    if out.len() > before || hops == 0 {
        return;
    }
    for (next_file, next_name) in lookup.forwarded(file, name) {
        definitions_of(lookup, &next_file, &next_name, hops - 1, seen, out);
    }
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
