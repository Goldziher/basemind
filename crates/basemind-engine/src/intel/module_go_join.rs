//! The package join: Go names bound across the files of a package and through package-qualified
//! selectors.
//!
//! A Go package is a directory, and the files of one directory with the same `package` clause share
//! one scope. The per-file pass records each file's top-level declarations as exports (methods as
//! `Type.Method`), its imports, and the references it could not bind as
//! [`UnboundRef`](crate::intel::model::UnboundRef)s; this join binds the third to the first.
//!
//! - A bare name binds to every export of that name in the other files of the importer's directory
//!   that have the importer's package clause (a name declared twice binds to both). A `package x_test`
//!   file is a package of its own: it neither sees the files of `x` nor is seen by them, and reaches
//!   `x` through an import as any other package does.
//! - `pkg.Name`, where `pkg` is a name the file's import binds, binds to the exported `Name` of the
//!   files the import resolved to (the non-test files of the package directory, see
//!   [`GoModules::resolve_path`]).
//! - `T.Method` on a type no rule binds binds to the method export of that name in the package.
//! - Build tags and `_test.go` files are no part of the match: every file of the directory takes part,
//!   so a name defined under two tags binds to both.
//!
//! [`bind`] is a pure function of the facts; [`GoModules::join`] reads them from the store and records
//! the directory of the importer and, through the import resolver, the directory of every package it
//! consults as a probe, so a file added to, changed in or removed from one of them re-stitches the
//! importer and its edges stay exact. It reuses the matching of the Terraform join
//! ([`crate::intel::module_terraform::directory_join`]).

use std::sync::Arc;

use super::{GoModules, is_go_file};
use crate::intel::model::{FileResolvedRefs, ImportEdge, UnboundRef};
use crate::intel::module_resolver::{ModuleTarget, Probe, join, parent_dir};
use crate::intel::module_terraform::directory_join::{DeclaringFile, Join, JoinedEdge, declared};
use crate::intel::resolver_io;
use crate::store::Store;

/// A file of a package directory: its package clause and the names it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoFile {
    pub declaring: DeclaringFile,
    pub package: String,
}

/// The edges binding `unbound` (the references `importer`, of `package`, left unbound) to the
/// declarations of `siblings` (the files of its directory) and, for `pkg.Name`, to the files
/// `files_of` lists for the import `pkg` names among `imports`. Sorted and free of duplicates.
pub(crate) fn bind(
    importer: &str,
    package: &str,
    unbound: &[UnboundRef],
    imports: &[ImportEdge],
    siblings: &[Arc<GoFile>],
    files_of: &mut dyn FnMut(&str) -> Vec<Arc<GoFile>>,
) -> Vec<JoinedEdge> {
    let same_package: Vec<&DeclaringFile> = siblings
        .iter()
        .filter(|file| file.package == package)
        .map(|file| &file.declaring)
        .collect();
    let mut edges = Vec::new();
    for reference in unbound {
        if let [local, member] = reference.path.as_slice()
            && let Some(import) = imports
                .iter()
                .find(|import| !import.module_only && import.local == *local)
        {
            if is_exported(member) {
                let files = files_of(&import.specifier);
                declared(
                    files.iter().map(|file| &file.declaring),
                    member,
                    None,
                    reference.start,
                    &mut edges,
                );
            }
            continue;
        }
        declared(
            same_package.iter().copied(),
            &reference.qualified_name(),
            Some(importer),
            reference.start,
            &mut edges,
        );
    }
    edges.sort_unstable();
    edges.dedup();
    edges
}

/// Whether another package can name `name`: it starts with an upper-case letter.
fn is_exported(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

impl GoModules {
    /// Bind the references `importer` left unbound (`refs`) across its package and through its
    /// imports. Empty, and no directory probed, for a file that left nothing unbound.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        refs: &FileResolvedRefs,
    ) -> Join {
        if refs.unbound.is_empty() || !importer.ends_with(".go") {
            return Join::default();
        }
        let siblings = self.directory_files(store, probe, parent_dir(importer));
        let module = self.module_of(probe, importer);
        let edges = bind(
            importer,
            &refs.package,
            &refs.unbound,
            &refs.imports,
            &siblings,
            &mut |specifier: &str| match self.resolve_path(probe, module.as_ref(), specifier) {
                ModuleTarget::Files(files) => files.iter().map(|file| self.declaring(store, file)).collect(),
                _ => Vec::new(),
            },
        );
        Join { edges, probed: true }
    }

    /// What the `.go` files of `dir`, tests included, declare. Records `dir` as a probe on every
    /// call, whether or not the listing was cached, so adding or removing a file re-stitches whoever
    /// asked.
    fn directory_files(&mut self, store: &Store, probe: &mut Probe<'_>, dir: &str) -> Vec<Arc<GoFile>> {
        probe.probes.insert_dir(dir);
        let (root, indexed) = (probe.root, probe.indexed);
        let files = self
            .directories
            .entry(dir.to_string())
            .or_insert_with_key(|dir| {
                go_files(&root.join(dir))
                    .into_iter()
                    .map(|name| join(dir, &name))
                    .filter(|file| indexed(file))
                    .collect()
            })
            .clone();
        files.iter().map(|file| self.declaring(store, file)).collect()
    }

    /// The package clause and exports of `path`, read once per stitch.
    fn declaring(&mut self, store: &Store, path: &str) -> Arc<GoFile> {
        if let Some(known) = self.declarations.get(path) {
            return Arc::clone(known);
        }
        let (package, exports) = store
            .lookup(path)
            .and_then(|entry| store.read_resolved_by_hex(&entry.hash_hex).ok().flatten())
            .map(|refs| (refs.package, refs.exports))
            .unwrap_or_default();
        let file = Arc::new(GoFile {
            declaring: DeclaringFile {
                path: path.to_string(),
                exports,
            },
            package,
        });
        self.declarations.insert(path.to_string(), Arc::clone(&file));
        file
    }
}

/// The sorted names of the `.go` files of a directory, tests included.
fn go_files(dir: &std::path::Path) -> Vec<String> {
    let Ok(entries) = resolver_io::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_go_file(name))
        .collect();
    names.sort_unstable();
    names
}

#[cfg(test)]
#[path = "module_go_join_tests.rs"]
mod tests;
