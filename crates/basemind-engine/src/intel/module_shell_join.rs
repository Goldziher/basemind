//! The `source` join: shell commands bound to functions of the scripts a file sources.
//!
//! A script that runs `source ./lib.sh` or `. ./lib.sh` can call every function `lib.sh` defines, and
//! every function of the scripts `lib.sh` sources in turn. The per-file pass records the functions a
//! file defines as exports and the command words it left unbound (a command the file defines a
//! function for binds in the file, so a local definition shadows a sourced one); this join binds the
//! second to the first.
//!
//! - The scripts a file reaches are its `source` closure, read in levels: the scripts it sources
//!   (level 0), the scripts those source (level 1), and so on to [`MAX_SOURCE_DEPTH`] levels or
//!   [`MAX_SOURCED_FILES`] scripts. A script reached twice is kept at the nearer level.
//! - A command binds to the functions of that name in the nearest level that defines one, so a
//!   function a script sources directly wins over one it reaches through another script. A name
//!   defined in several scripts of that level binds to each.
//! - Every path the closure consulted is a probe of the importer, so a script added to, changed in or
//!   removed from the closure re-stitches the importer and its edges stay exact.
//!
//! [`bind`] is a pure function of the facts; [`ShellSources::join`] reads them from the store.

use std::sync::Arc;

use ahash::{AHashMap, AHashSet};

use super::ShellSources;
use crate::extract::Import;
use crate::intel::model::{ExportEdge, FileResolvedRefs, UnboundRef};
use crate::intel::module_resolver::{ModuleTarget, Probe};
use crate::intel::module_terraform::directory_join::{DeclaringFile, Join, JoinedEdge, declared};
use crate::store::Store;

/// How many levels of `source` the closure follows.
pub(crate) const MAX_SOURCE_DEPTH: usize = 4;

/// How many scripts the closure of one file holds, so a script that sources a tree of scripts reads
/// a bounded part of it.
pub(crate) const MAX_SOURCED_FILES: usize = 64;

/// The edges binding the commands `unbound` left unbound to the functions of `levels`: the scripts
/// the importer reaches, nearest first. Sorted and free of duplicates.
pub(crate) fn bind(unbound: &[UnboundRef], levels: &[Vec<DeclaringFile>]) -> Vec<JoinedEdge> {
    let mut edges = Vec::new();
    for reference in unbound {
        let name = reference.qualified_name();
        for files in levels {
            let before = edges.len();
            declared(files.iter(), &name, None, reference.start, &mut edges);
            if edges.len() > before {
                break;
            }
        }
    }
    edges.sort_unstable();
    edges.dedup();
    edges
}

/// What the closure reads of one script: the functions it defines and the indexed scripts it sources.
#[derive(Debug, Default)]
pub(crate) struct Script {
    pub exports: Vec<ExportEdge>,
    pub sourced: Vec<String>,
}

/// The scripts reached from `importer` through `direct` (the scripts it sources), by level, with
/// `read` giving what each one defines and sources. A script seen at a nearer level is not listed
/// again, which also ends a cycle of scripts that source each other.
pub(crate) fn closure(
    importer: &str,
    direct: Vec<String>,
    read: &mut dyn FnMut(&str) -> Script,
) -> Vec<Vec<DeclaringFile>> {
    let mut seen: AHashSet<String> = AHashSet::from([importer.to_string()]);
    let mut next = direct;
    let mut levels = Vec::new();
    for _ in 0..MAX_SOURCE_DEPTH {
        let room = MAX_SOURCED_FILES.saturating_sub(seen.len() - 1);
        let level: Vec<String> = next
            .into_iter()
            .filter(|file| seen.insert(file.clone()))
            .take(room)
            .collect();
        if level.is_empty() {
            break;
        }
        next = Vec::new();
        let mut files = Vec::with_capacity(level.len());
        for path in level {
            let script = read(&path);
            next.extend(script.sourced);
            files.push(DeclaringFile {
                path,
                exports: script.exports,
            });
        }
        levels.push(files);
    }
    levels
}

/// What the store holds of one script, for [`ShellSources`]'s cache.
#[derive(Debug)]
pub(crate) struct ScriptFacts {
    imports: Vec<Import>,
    exports: Vec<ExportEdge>,
}

impl ShellSources {
    /// Bind the commands `importer` left unbound (`refs`, read from the outline `content_hash`) to
    /// the functions of the scripts it sources. Empty, and nothing probed, for a file that left no
    /// command unbound.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        content_hash: &str,
        refs: &FileResolvedRefs,
    ) -> Join {
        if refs.unbound.is_empty() {
            return Join::default();
        }
        let imports = store
            .read_l1_by_hex(content_hash)
            .ok()
            .flatten()
            .map(|l1| l1.imports)
            .unwrap_or_default();
        let direct = self.sourced(probe, importer, &imports);
        let levels = closure(importer, direct, &mut |file| {
            let facts = self.facts(store, file);
            Script {
                exports: facts.exports.clone(),
                sourced: self.sourced(probe, file, &facts.imports),
            }
        });
        Join {
            edges: bind(&refs.unbound, &levels),
            probed: true,
        }
    }

    /// The indexed files `importer`'s `source` commands name.
    fn sourced(&mut self, probe: &mut Probe<'_>, importer: &str, imports: &[Import]) -> Vec<String> {
        self.resolve(probe, importer, imports)
            .into_iter()
            .filter_map(|import| match import.target {
                ModuleTarget::Files(files) => Some(files),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// What the script `path` sources and defines; empty for a file the store cannot read.
    fn facts(&mut self, store: &Store, path: &str) -> Arc<ScriptFacts> {
        if let Some(known) = self.scripts.get(path) {
            return Arc::clone(known);
        }
        let entry = store.lookup(path);
        let imports = entry
            .as_ref()
            .and_then(|entry| store.read_l1_by_hex(&entry.hash_hex).ok().flatten())
            .map(|l1| l1.imports)
            .unwrap_or_default();
        let exports = entry
            .as_ref()
            .and_then(|entry| store.read_resolved_by_hex(&entry.hash_hex).ok().flatten())
            .map(|refs| refs.exports)
            .unwrap_or_default();
        let facts = Arc::new(ScriptFacts { imports, exports });
        self.scripts.insert(path.to_string(), Arc::clone(&facts));
        facts
    }
}

/// The per-stitch cache of what each script of a closure sources and defines.
pub(crate) type ScriptCache = AHashMap<String, Arc<ScriptFacts>>;

#[cfg(test)]
#[path = "module_shell_join_tests.rs"]
mod tests;
