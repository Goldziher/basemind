//! PHP fully-qualified-name resolution for the cross-file stitch (feature `code-intel-php`).
//!
//! An import of the PHP engine ([`crate::intel::php_mago`]) names a class, interface, trait, enum,
//! function or constant by its fully-qualified name. The file declaring it is found the way
//! `module_php.rs` finds the target of a `use`: through the PSR-4 roots of the nearest
//! `composer.json` above the importer, then through the namespace index, which knows the files
//! declaring each namespace and the names each declares. A name neither source places, or that more
//! than one indexed file declares, resolves to `None`: it is a package dependency or a built-in.
//!
//! Every manifest and candidate file consulted is recorded as a probe, so the incremental re-stitch
//! finds the importer when one of them changes.

use std::path::Path;
use std::sync::{Arc, Mutex};

use ahash::AHashMap;

use super::{FsProbeCache, ProbeSet, probe_file};
use crate::intel::model::ImportEdge;
use crate::intel::module_namespaces::{NamespaceIndex, namespace_target};
use crate::intel::module_php::{Composer, MANIFEST, psr4_candidates};
use crate::intel::module_resolver::{ModuleTarget, Probe, join, parent_dir};
use crate::intel::resolver_io::{self, Coverage};
use crate::path::RelPath;

/// Resolves PHP fully-qualified names to the files declaring them.
#[derive(Default)]
pub struct PhpResolver {
    /// Manifest path -> its PSR-4 roots; `None` when the manifest is missing or unreadable.
    composers: Mutex<AHashMap<String, Option<Arc<Composer>>>>,
    namespaces: Arc<NamespaceIndex>,
    fs: Arc<FsProbeCache>,
}

impl PhpResolver {
    /// This resolver, probing files through `fs`, a cache shared with other resolvers.
    pub(crate) fn with_fs(self, fs: Arc<FsProbeCache>) -> Self {
        Self { fs, ..self }
    }

    /// The resolver of a stitch over `store`: PSR-4 first, then the namespace index of the store's
    /// current generation.
    pub(crate) fn for_stitch(store: &crate::store::Store, fs: &Arc<FsProbeCache>) -> Self {
        Self {
            namespaces: store
                .namespace_cache
                .get_or_build(store.index.generation, || NamespaceIndex::build(store)),
            ..Self::default().with_fs(Arc::clone(fs))
        }
    }

    /// The file declaring `import`'s fully-qualified name, or `None` when no source places it.
    pub(crate) fn resolve(
        &self,
        root: &Path,
        importer_rel: &str,
        import: &ImportEdge,
        probes: &mut ProbeSet,
    ) -> Option<RelPath> {
        let fqn = import.specifier.trim_start_matches('\\');
        if fqn.is_empty() {
            return None;
        }
        self.through_psr4(root, importer_rel, fqn, probes)
            .or_else(|| self.through_namespaces(root, fqn, probes))
    }

    fn through_psr4(&self, root: &Path, importer_rel: &str, fqn: &str, probes: &mut ProbeSet) -> Option<RelPath> {
        let (manifest_dir, composer) = self.composer_of(root, importer_rel, probes)?;
        psr4_candidates(&manifest_dir, &composer, fqn)
            .into_iter()
            .find_map(|candidate| probe_file(root, &root.join(candidate), probes, &self.fs))
    }

    /// The one indexed file the namespace index says declares `fqn`.
    fn through_namespaces(&self, root: &Path, fqn: &str, probes: &mut ProbeSet) -> Option<RelPath> {
        let parts: Vec<String> = fqn.split('\\').map(str::to_string).collect();
        let mut probe = Probe {
            root,
            indexed: &|_| false,
            probes,
        };
        match namespace_target(&mut probe, &self.namespaces, &parts, '\\', true)? {
            ModuleTarget::Files(files) if files.len() == 1 => Some(RelPath::from(files[0].as_str())),
            _ => None,
        }
    }

    /// The nearest `composer.json` above `importer_rel` and its directory. Each manifest read is
    /// parsed once per resolver and recorded as a probe for every importer that consults it.
    fn composer_of(&self, root: &Path, importer_rel: &str, probes: &mut ProbeSet) -> Option<(String, Arc<Composer>)> {
        let mut dir = parent_dir(importer_rel);
        loop {
            let manifest = join(dir, MANIFEST);
            probes.insert_rel(&RelPath::from(manifest.as_str()));
            if let Some(composer) = self.manifest(root, &manifest) {
                return Some((dir.to_string(), composer));
            }
            if dir.is_empty() {
                return None;
            }
            dir = parent_dir(dir);
        }
    }

    fn manifest(&self, root: &Path, manifest: &str) -> Option<Arc<Composer>> {
        let mut composers = self.composers.lock().unwrap_or_else(|poison| poison.into_inner());
        composers
            .entry(manifest.to_string())
            .or_insert_with(|| {
                resolver_io::read_to_string(&root.join(manifest), Coverage::Probed)
                    .ok()
                    .map(|text| Arc::new(Composer::parse(&text)))
            })
            .clone()
    }
}

#[cfg(test)]
#[path = "resolver_php_tests.rs"]
mod tests;
