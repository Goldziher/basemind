//! GraphQL schema and document references, bound across the files of a schema root.
//!
//! A GraphQL schema is split over many files, and the operations written against it live in others,
//! so a name in one file is defined in another. The files of a *schema root* (a directory) are read
//! together: [`module_graphql_analysis`](super::module_graphql_analysis) parses them with
//! `apollo-compiler`, indexes their definitions and binds the references of the importer.
//!
//! A file's root is, in order:
//!
//! 1. the deepest `[code_intel.graphql] schema_roots` directory that contains it;
//! 2. the nearest ancestor directory holding a GraphQL tooling config (`graphql.config.*`,
//!    `.graphqlrc*`, `codegen.yml`, `codegen.yaml`);
//! 3. the nearest ancestor directory holding a `schema.graphql` or `schema.graphqls`;
//! 4. the file's own directory.
//!
//! Every directory listed and every file read is recorded as a probe of the importer, so adding,
//! removing or changing any file of the root re-stitches its files, and an unchanged rescan reads
//! nothing again. A root of more than [`MAX_FILES`] files or [`MAX_BYTES`] bytes is not resolved: the
//! files keep their tree-sitter extraction.

use std::sync::Arc;

use ahash::AHashMap;

use crate::config::CodeIntelConfig;
use crate::intel::module_graphql_analysis::Analysis;
use crate::intel::module_resolver::{Probe, join, parent_dir, strip_dir};
use crate::intel::module_terraform::directory_join::Join;
use crate::intel::resolver_io::{self, Coverage};

/// Extensions of GraphQL files.
const EXTENSIONS: [&str; 3] = ["graphql", "graphqls", "gql"];

/// Directories that hold dependencies or build output, never part of a schema root.
const SKIPPED_DIRS: [&str; 4] = ["node_modules", "target", "dist", "build"];

/// Files a schema root may hold before it is left unresolved.
const MAX_FILES: usize = 2_000;

/// Bytes of GraphQL source a schema root may hold before it is left unresolved.
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Whether `path` names a GraphQL file.
pub(crate) fn is_graphql_file(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, extension)| EXTENSIONS.contains(&extension))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    name: String,
    dir: bool,
}

/// What reading one schema root produced.
struct Root {
    /// The directories listed, which a file added to or removed from re-stitches the importer.
    dirs: Vec<String>,
    /// The files read.
    files: Vec<String>,
    /// `None` when the root is over its bounds.
    analysis: Option<Arc<Analysis>>,
}

/// Binds GraphQL references across a schema root. Caches directory listings and the analysis of each
/// root for one stitch.
#[derive(Default)]
pub struct GraphqlSchemas {
    listings: AHashMap<String, Arc<Vec<Entry>>>,
    roots: AHashMap<String, Arc<Root>>,
}

impl GraphqlSchemas {
    /// The edges from the references of `importer` to definitions in the other files of its schema
    /// root. Empty, and nothing probed, for a file that is no GraphQL file or when the resolver is
    /// switched off.
    pub(crate) fn join(&mut self, probe: &mut Probe<'_>, intel: &CodeIntelConfig, importer: &str) -> Join {
        if !intel.graphql_resolver || !is_graphql_file(importer) {
            return Join::default();
        }
        let dir = parent_dir(importer);
        let root_dir = configured_root(&intel.graphql.schema_roots, dir)
            .unwrap_or_else(|| infer_root(dir, &mut |candidate| self.listing(probe, candidate)));
        let root = self.root(probe, &root_dir);
        for dir in &root.dirs {
            probe.probes.insert_dir(dir);
        }
        for file in &root.files {
            probe.record(file);
        }
        let edges = root
            .analysis
            .as_ref()
            .map(|analysis| analysis.edges_for(importer))
            .unwrap_or_default();
        Join { edges, probed: true }
    }

    /// The entries of `dir`, sorted by name. Records `dir` as a probe on every call.
    fn listing(&mut self, probe: &mut Probe<'_>, dir: &str) -> Arc<Vec<Entry>> {
        probe.probes.insert_dir(dir);
        let root = probe.root;
        Arc::clone(self.listings.entry(dir.to_string()).or_insert_with(|| {
            let mut entries: Vec<Entry> = resolver_io::read_dir(&root.join(dir))
                .map(|listed| {
                    listed
                        .filter_map(Result::ok)
                        .filter_map(|entry| {
                            let dir = entry.file_type().ok()?.is_dir();
                            Some(Entry {
                                name: entry.file_name().into_string().ok()?,
                                dir,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            entries.sort_unstable_by(|left, right| left.name.cmp(&right.name));
            Arc::new(entries)
        }))
    }

    fn root(&mut self, probe: &mut Probe<'_>, root_dir: &str) -> Arc<Root> {
        if let Some(known) = self.roots.get(root_dir) {
            return Arc::clone(known);
        }
        let root = Arc::new(self.read_root(probe, root_dir));
        self.roots.insert(root_dir.to_string(), Arc::clone(&root));
        root
    }

    fn read_root(&mut self, probe: &mut Probe<'_>, root_dir: &str) -> Root {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let mut pending = vec![root_dir.to_string()];
        while let Some(dir) = pending.pop() {
            for entry in self.listing(probe, &dir).iter() {
                let path = join(&dir, &entry.name);
                if entry.dir {
                    if !entry.name.starts_with('.') && !SKIPPED_DIRS.contains(&entry.name.as_str()) {
                        pending.push(path);
                    }
                } else if is_graphql_file(&entry.name) && (probe.indexed)(&path) {
                    files.push(path);
                }
            }
            dirs.push(dir);
        }
        files.sort_unstable();
        let analysis = read_sources(probe, &files).map(|sources| Arc::new(Analysis::build(sources)));
        if analysis.is_none() {
            tracing::warn!(
                root = root_dir,
                files = files.len(),
                "graphql: schema root over its bounds — not resolved"
            );
        }
        Root { dirs, files, analysis }
    }
}

/// The text of `files`, or `None` when there are too many or they hold too many bytes.
fn read_sources(probe: &Probe<'_>, files: &[String]) -> Option<Vec<(String, String)>> {
    if files.len() > MAX_FILES {
        return None;
    }
    let mut bytes = 0;
    let mut sources = Vec::with_capacity(files.len());
    for file in files {
        let Ok(text) = resolver_io::read_to_string(&probe.root.join(file), Coverage::Probed) else {
            continue;
        };
        bytes += text.len();
        if bytes > MAX_BYTES {
            return None;
        }
        sources.push((file.clone(), text));
    }
    Some(sources)
}

/// The deepest of the configured roots that contains `dir`.
fn configured_root(roots: &[String], dir: &str) -> Option<String> {
    roots
        .iter()
        .map(|root| root.trim_start_matches("./").trim_matches('/'))
        .filter(|root| root.is_empty() || dir == *root || strip_dir(dir, root).is_some())
        .max_by_key(|root| root.len())
        .map(str::to_string)
}

fn is_config_marker(name: &str) -> bool {
    name.starts_with("graphql.config.")
        || name == ".graphqlrc"
        || name.starts_with(".graphqlrc.")
        || matches!(name, "codegen.yml" | "codegen.yaml")
}

fn is_schema_file(name: &str) -> bool {
    matches!(name, "schema.graphql" | "schema.graphqls")
}

/// The root of a file in `dir` when none is configured: see the module documentation.
fn infer_root(dir: &str, listing: &mut dyn FnMut(&str) -> Arc<Vec<Entry>>) -> String {
    let mut ancestors = vec![dir];
    let mut current = dir;
    while !current.is_empty() {
        current = parent_dir(current);
        ancestors.push(current);
    }
    let markers: [fn(&str) -> bool; 2] = [is_config_marker, is_schema_file];
    for marker in markers {
        for ancestor in &ancestors {
            if listing(ancestor).iter().any(|entry| !entry.dir && marker(&entry.name)) {
                return (*ancestor).to_string();
            }
        }
    }
    dir.to_string()
}

#[cfg(test)]
#[path = "module_graphql_tests.rs"]
mod tests;
