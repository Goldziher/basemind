//! Edges from a compiler index that is not SCIP (Haskell `hiedb`, Swift and Objective-C index stores,
//! issues #819 and #820).
//!
//! Those adapters read a use and its definition as two source positions the compiler printed (a line
//! and a column, both counted from one). This module turns them into byte-offset
//! [`ScipEdgeRow`]s under the same freshness rule as the SCIP documents: a file modified after the index
//! was built contributes nothing, and a position that does not land on a character boundary of the
//! file as it is now is dropped, so an edit never leaves an edge on a wrong span.
//!
//! Both ends of an edge point at the start of the name (the compilers print no end the stage keys on).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ahash::AHashMap;

use super::ingest::{SourceFile, SourceProvider};
use super::paths;
use super::position::LineIndex;
use super::proto::PositionEncoding;
use crate::index::writer::scip_edges::ScipEdgeRow;
use crate::path::RelPath;

/// A position a compiler printed: a path as the compiler saw it, a one-based line and a one-based
/// column in the compiler's own unit (see [`convert`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub path: String,
    pub line: u32,
    pub column: u32,
}

/// One use bound to one definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteEdge {
    pub use_site: Site,
    pub def_site: Site,
}

/// What [`convert`] produced.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Conversion {
    /// The edge rows of each use file, sorted, with no duplicate.
    pub files: BTreeMap<String, Vec<ScipEdgeRow>>,
    /// Repo-relative files the index names that changed after it was built.
    pub stale_paths: Vec<String>,
    /// Edges dropped for an unsafe, unindexed or stale path or a position the file no longer holds.
    pub dropped: u64,
}

impl Conversion {
    /// Edges that will be written.
    pub fn edges(&self) -> u64 {
        self.files.values().map(|rows| rows.len() as u64).sum()
    }
}

struct Loaded {
    source: SourceFile,
    lines: LineIndex,
}

/// Caches each file once: its bytes, its line index and whether it is still as old as the index.
struct Files<'a> {
    root: PathBuf,
    sources: &'a dyn SourceProvider,
    index_modified: Option<SystemTime>,
    loaded: AHashMap<String, Option<Loaded>>,
    stale: BTreeSet<String>,
}

impl<'a> Files<'a> {
    fn new(root: &Path, sources: &'a dyn SourceProvider, index_modified: Option<SystemTime>) -> Self {
        Self {
            root: root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
            sources,
            index_modified,
            loaded: AHashMap::new(),
            stale: BTreeSet::new(),
        }
    }

    /// `path` as a repo-relative path, when it is one inside the repository.
    fn relative(&self, path: &str) -> Option<String> {
        let relative = match Path::new(path).strip_prefix(&self.root) {
            Ok(inside) => inside.to_str()?,
            Err(_) if Path::new(path).is_absolute() => return None,
            Err(_) => path,
        };
        paths::repo_relative("", relative)
    }

    fn load(&mut self, rel: &str) -> Option<&Loaded> {
        if !self.loaded.contains_key(rel) {
            let loaded = self.load_uncached(rel);
            self.loaded.insert(rel.to_string(), loaded);
        }
        self.loaded.get(rel)?.as_ref()
    }

    fn load_uncached(&mut self, rel: &str) -> Option<Loaded> {
        self.sources.language(rel)?;
        let source = self.sources.read(rel)?;
        let changed = match (self.index_modified, source.modified) {
            (Some(index), Some(file)) => file > index,
            _ => false,
        };
        if changed {
            self.stale.insert(rel.to_string());
            return None;
        }
        let lines = LineIndex::new(&source.bytes)?;
        Some(Loaded { source, lines })
    }

    fn offset(&mut self, rel: &str, site: &Site, encoding: PositionEncoding) -> Option<u32> {
        let loaded = self.load(rel)?;
        let line = site.line.checked_sub(1)?;
        let column = site.column.checked_sub(1)?;
        loaded.lines.byte_offset(&loaded.source.bytes, line, column, encoding)
    }
}

/// Byte-offset rows for `edges`. `encoding` is the unit of the columns: UTF-32 for GHC (characters),
/// UTF-8 for clang and swiftc (bytes). Only files the store indexes, and that are no newer than
/// `index_modified`, are read.
pub fn convert(
    root: &Path,
    edges: &[SiteEdge],
    encoding: PositionEncoding,
    index_modified: Option<SystemTime>,
    sources: &dyn SourceProvider,
) -> Conversion {
    let mut files = Files::new(root, sources, index_modified);
    let mut rows: BTreeMap<String, BTreeSet<(u32, String, u32)>> = BTreeMap::new();
    let mut dropped = 0u64;
    for edge in edges {
        let paths = files
            .relative(&edge.use_site.path)
            .zip(files.relative(&edge.def_site.path));
        let resolved = paths.and_then(|(use_rel, def_rel)| {
            let use_start = files.offset(&use_rel, &edge.use_site, encoding)?;
            let def_start = files.offset(&def_rel, &edge.def_site, encoding)?;
            Some((use_rel, use_start, def_rel, def_start))
        });
        match resolved {
            Some((use_rel, use_start, def_rel, def_start)) => {
                if (use_rel.as_str(), use_start) != (def_rel.as_str(), def_start) {
                    rows.entry(use_rel).or_default().insert((use_start, def_rel, def_start));
                }
            }
            None => dropped += 1,
        }
    }
    Conversion {
        files: rows
            .into_iter()
            .map(|(use_rel, set)| {
                let rows = set
                    .into_iter()
                    .map(|(use_start, def_path, def_start)| ScipEdgeRow {
                        use_start,
                        def_path: RelPath::from(def_path),
                        def_start,
                    })
                    .collect();
                (use_rel, rows)
            })
            .collect(),
        stale_paths: files.stale.into_iter().collect(),
        dropped,
    }
}

#[cfg(test)]
#[path = "compiler_edges_tests.rs"]
mod tests;
