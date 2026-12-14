//! The import join: Protocol Buffers type references bound across files by protoc's scoping rules.
//!
//! The per-file pass ([`crate::intel::proto_facts`]) binds every reference the file's own
//! declarations name and records the others as [`UnboundRef`]s whose path is `[scope, name as
//! written]`. This join binds those to the declarations of the files the importer can see:
//!
//! - the files its `import` statements resolve to ([`ProtoImports`]), and
//! - the files those re-export with `import public`, followed transitively.
//!
//! A name is looked up as protoc does ([`candidates`]): the innermost scope outwards, then the package
//! prefixes, a leading dot naming the symbol absolutely. The first qualified name any visible file
//! declares wins, and every visible file that declares it gets an edge. An import that stays external
//! (the bundled `google/` files) or unresolved contributes no declarations.
//!
//! [`bind`] is a pure function of the facts. [`ProtoImports::join`] reads them from the store and
//! records every file it consulted as a probe of the importer, so changing an imported file
//! re-stitches its importers.

use std::sync::Arc;

use ahash::{AHashMap, AHashSet};

use super::module_proto::ProtoImports;
use crate::extract::Import;
use crate::intel::model::{ExportEdge, FileResolvedRefs, UnboundRef};
use crate::intel::module_resolver::{ModuleTarget, Probe};
use crate::intel::module_terraform::directory_join::{Join, JoinedEdge};
use crate::intel::proto_facts::candidates;
use crate::store::Store;

/// A visible file and the names it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclaringFile {
    pub path: String,
    pub exports: Vec<ExportEdge>,
}

/// The edges binding `unbound` to the declarations of `visible`, sorted and free of duplicates.
pub(crate) fn bind(unbound: &[UnboundRef], visible: &[Arc<DeclaringFile>]) -> Vec<JoinedEdge> {
    let mut declared: AHashMap<&str, Vec<(&str, u32)>> = AHashMap::new();
    for file in visible {
        for export in &file.exports {
            declared
                .entry(export.name.as_str())
                .or_default()
                .push((file.path.as_str(), export.name_start));
        }
    }
    let mut edges = Vec::new();
    for reference in unbound {
        let [scope, written] = reference.path.as_slice() else {
            continue;
        };
        let found = candidates(scope, written)
            .into_iter()
            .find_map(|name| declared.get(name.as_str()));
        edges.extend(found.into_iter().flatten().map(|(def, def_start)| JoinedEdge {
            use_start: reference.start,
            def: (*def).to_string(),
            def_start: *def_start,
        }));
    }
    edges.sort_unstable();
    edges.dedup();
    edges
}

/// Whether an import statement is `import public "..."`.
fn is_public(import: &Import) -> bool {
    import
        .raw
        .trim_start()
        .strip_prefix("import")
        .is_some_and(|rest| rest.trim_start().starts_with("public"))
}

impl ProtoImports {
    /// Bind the references `importer` left unbound (`refs`) to the declarations of the files it
    /// imports. Empty, and nothing probed, for a file that left nothing unbound.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        refs: &FileResolvedRefs,
    ) -> Join {
        if refs.unbound.is_empty() {
            return Join::default();
        }
        let visible = self.visible(store, probe, importer);
        Join {
            edges: bind(&refs.unbound, &visible),
            probed: true,
        }
    }

    /// The files `importer` sees: its imports and the `import public` closure of each. Every one is
    /// recorded as a probe.
    fn visible(&mut self, store: &Store, probe: &mut Probe<'_>, importer: &str) -> Vec<Arc<DeclaringFile>> {
        let mut seen: AHashSet<String> = AHashSet::new();
        seen.insert(importer.to_string());
        let mut order = Vec::new();
        let mut pending = self.targets(store, probe, importer, false);
        while let Some(path) = pending.pop() {
            if !seen.insert(path.clone()) {
                continue;
            }
            pending.extend(self.targets(store, probe, &path, true));
            order.push(path);
        }
        order.sort_unstable();
        order.iter().map(|path| self.declaring(store, path)).collect()
    }

    /// The files the imports of `path` resolve to; only the public ones when `public_only`.
    fn targets(&mut self, store: &Store, probe: &mut Probe<'_>, path: &str, public_only: bool) -> Vec<String> {
        let Some(imports) = store
            .lookup(path)
            .and_then(|entry| store.read_l1_by_hex(&entry.hash_hex).ok().flatten())
            .map(|l1| l1.imports)
        else {
            return Vec::new();
        };
        let imports: Vec<Import> = imports
            .into_iter()
            .filter(|import| !public_only || is_public(import))
            .collect();
        self.resolve(probe, path, &imports)
            .into_iter()
            .filter_map(|import| match import.target {
                ModuleTarget::Files(files) => Some(files),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// What `path` declares, read once per stitch.
    fn declaring(&mut self, store: &Store, path: &str) -> Arc<DeclaringFile> {
        if let Some(known) = self.declarations.get(path) {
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
        self.declarations.insert(path.to_string(), Arc::clone(&file));
        file
    }
}

#[cfg(test)]
#[path = "proto_join_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "proto_agreement_tests.rs"]
mod agreement_tests;
