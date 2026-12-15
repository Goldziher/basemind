//! Finding external-index artefacts on disk and resolving a configured entry's path.
//!
//! Only regular files and real directories are followed: a symlink is never traversed, so a
//! repository cannot point discovery outside itself. The search is shallow and bounded; it reads
//! directory listings and file metadata, never file contents.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use globset::GlobBuilder;

use crate::config::ExternalIndexFormat;

/// Directories searched for `*.scip` files, besides the repository root.
const SCIP_DIRS: [&str; 3] = [".scip", "build", "target"];
/// Directories whose entries the glob walk will visit at most, so a pattern over a huge tree stops.
const MAX_WALK_ENTRIES: usize = 20_000;
/// Directory depth the glob walk descends below its base.
const MAX_WALK_DEPTH: usize = 8;

/// A file an entry resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified: Option<SystemTime>,
}

/// An artefact found without configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artefact {
    /// Repo-relative path, forward slashes.
    pub rel: String,
    pub path: PathBuf,
    pub format: ExternalIndexFormat,
    pub size_bytes: u64,
    pub modified: Option<SystemTime>,
}

/// The external-index artefacts under `root`, sorted by path: `*.scip` files at the root and under
/// `.scip/`, `build/` and `target/`; a `hiedb` database (`*.hiedb` at the root or inside `.hie/`); and
/// SwiftPM index stores (`.build/<triple>/index/store`). Each is reported, never used, unless the
/// configuration lists it or turns `auto_detect` on.
pub fn discover(root: &Path) -> Vec<Artefact> {
    let mut found = Vec::new();
    collect_with_extension(root, "", "scip", ExternalIndexFormat::Scip, &mut found);
    for dir in SCIP_DIRS {
        collect_with_extension(root, dir, "scip", ExternalIndexFormat::Scip, &mut found);
    }
    collect_with_extension(root, "", "hiedb", ExternalIndexFormat::Hiedb, &mut found);
    collect_with_extension(root, ".hie", "hiedb", ExternalIndexFormat::Hiedb, &mut found);
    collect_index_stores(root, &mut found);
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
    found
}

fn collect_with_extension(
    root: &Path,
    dir: &str,
    extension: &str,
    format: ExternalIndexFormat,
    out: &mut Vec<Artefact>,
) {
    let base = if dir.is_empty() {
        root.to_path_buf()
    } else {
        root.join(dir)
    };
    let Ok(entries) = std::fs::read_dir(&base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some(extension) {
            continue;
        }
        let Some(file) = regular_file(&path) else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if dir.is_empty() { name } else { format!("{dir}/{name}") };
        out.push(Artefact {
            rel,
            path,
            format,
            size_bytes: file.size_bytes,
            modified: file.modified,
        });
    }
}

fn collect_index_stores(root: &Path, out: &mut Vec<Artefact>) {
    let Ok(triples) = std::fs::read_dir(root.join(".build")) else {
        return;
    };
    for triple in triples.flatten() {
        let store = triple.path().join("index").join("store");
        let Ok(meta) = std::fs::symlink_metadata(&store) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        out.push(Artefact {
            rel: format!(".build/{}/index/store", triple.file_name().to_string_lossy()),
            path: store,
            format: ExternalIndexFormat::Indexstore,
            size_bytes: 0,
            modified: meta.modified().ok(),
        });
    }
}

/// `path` as a regular file (a symlink is not one), with its size and mtime.
fn regular_file(path: &Path) -> Option<FoundFile> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.is_file().then(|| FoundFile {
        path: path.to_path_buf(),
        size_bytes: meta.len(),
        modified: meta.modified().ok(),
    })
}

fn has_glob_chars(text: &str) -> bool {
    text.contains(['*', '?', '['])
}

/// The file a configured `pattern` names: the file itself, or for a glob the newest regular file it
/// matches. A relative pattern is rooted at `root`; matching is on the repo-relative path (or the
/// absolute one for an absolute pattern), with forward slashes.
pub fn match_entry_path(root: &Path, pattern: &str) -> Option<FoundFile> {
    if !has_glob_chars(pattern) {
        return regular_file(&root.join(pattern));
    }
    let matcher = GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .ok()?
        .compile_matcher();
    let literal_end = pattern.find(['*', '?', '[']).unwrap_or(pattern.len());
    let literal = &pattern[..literal_end];
    let base_rel = literal.rsplit_once('/').map_or("", |(dir, _)| dir);
    let base = if pattern.starts_with('/') && base_rel.is_empty() {
        PathBuf::from("/")
    } else {
        root.join(base_rel)
    };
    let mut best: Option<FoundFile> = None;
    let mut visited = 0usize;
    walk(&base, 0, &mut visited, &mut |path| {
        let candidate = display_relative(root, path);
        if !matcher.is_match(&candidate) && !matcher.is_match(path) {
            return;
        }
        let Some(file) = regular_file(path) else {
            return;
        };
        if best.as_ref().is_none_or(|current| file.modified > current.modified) {
            best = Some(file);
        }
    });
    best
}

/// The index-store directory a configured `pattern` names. An index store is a directory, so
/// [`match_entry_path`], which resolves regular files, cannot name it. Without glob characters the
/// pattern is the directory itself (a symlink is not followed); with them it is matched against the
/// SwiftPM stores [`discover`] finds, the newest one winning. Its size is zero: the store is read
/// by the toolchain, not by basemind.
pub fn match_store_dir(root: &Path, pattern: &str) -> Option<FoundFile> {
    let found = |path: PathBuf| {
        let meta = std::fs::symlink_metadata(&path)
            .ok()
            .filter(std::fs::Metadata::is_dir)?;
        Some(FoundFile {
            path,
            size_bytes: 0,
            modified: meta.modified().ok(),
        })
    };
    if !has_glob_chars(pattern) {
        return found(root.join(pattern));
    }
    let matcher = GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .ok()?
        .compile_matcher();
    let mut stores = Vec::new();
    collect_index_stores(root, &mut stores);
    stores
        .into_iter()
        .filter(|store| matcher.is_match(&store.rel))
        .max_by_key(|store| store.modified)
        .and_then(|store| found(store.path))
}

/// `path` relative to `root` with forward slashes, or the whole path when it is outside `root`.
fn display_relative(root: &Path, path: &Path) -> String {
    let shown = path.strip_prefix(root).unwrap_or(path);
    shown.to_string_lossy().replace('\\', "/")
}

fn walk(dir: &Path, depth: usize, visited: &mut usize, visit: &mut dyn FnMut(&Path)) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        *visited += 1;
        if *visited > MAX_WALK_ENTRIES {
            return;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(&path, depth + 1, visited, visit);
        } else if kind.is_file() {
            visit(&path);
        }
    }
}

#[cfg(test)]
#[path = "discover_tests.rs"]
mod tests;
