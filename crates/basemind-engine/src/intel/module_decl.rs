//! Shared pieces of the Java and C# file-level resolvers: cached directory listings, source reads
//! that record the file as a probe, and the scan for a file's `package` or `namespace` declarations.

use ahash::AHashMap;

use crate::intel::module_resolver::{Probe, join, parent_dir};
use crate::intel::resolver_io::{self, Coverage};

/// Per-resolver cache of directory listings. Asking for a directory always records it as a probe of
/// the importer, whether or not the cache answered, so adding or removing a file there re-stitches it.
#[derive(Default)]
pub(crate) struct DirListings {
    /// Directory -> the names of its files, or `None` when it is not a directory.
    dirs: AHashMap<String, Option<Vec<String>>>,
}

impl DirListings {
    fn listing(&mut self, probe: &mut Probe<'_>, dir: &str) -> &Option<Vec<String>> {
        probe.probes.insert_dir(dir);
        let root = probe.root;
        self.dirs
            .entry(dir.to_string())
            .or_insert_with_key(|dir| list_files(&root.join(dir)))
    }

    /// Whether `dir` exists as a directory.
    pub(crate) fn exists(&mut self, probe: &mut Probe<'_>, dir: &str) -> bool {
        self.listing(probe, dir).is_some()
    }

    /// The sorted indexed files of `dir` whose name ends with `suffix`.
    pub(crate) fn files(&mut self, probe: &mut Probe<'_>, dir: &str, suffix: &str) -> Vec<String> {
        let indexed = probe.indexed;
        self.listing(probe, dir)
            .iter()
            .flatten()
            .filter(|name| name.ends_with(suffix))
            .map(|name| join(dir, name))
            .filter(|file| indexed(file))
            .collect()
    }
}

fn list_files(dir: &std::path::Path) -> Option<Vec<String>> {
    let entries = resolver_io::read_dir(dir).ok()?;
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_unstable();
    Some(names)
}

/// `dir` and each of its ancestors, ending with the repository root `""`.
pub(crate) fn ancestors(dir: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(dir), |&dir| (!dir.is_empty()).then(|| parent_dir(dir)))
}

/// The text of the repo-relative file `rel`, recorded as a probe of the importer; `None` when it is
/// unreadable or not UTF-8.
pub(crate) fn read_source(probe: &mut Probe<'_>, rel: &str) -> Option<String> {
    probe.record(rel);
    resolver_io::read_to_string(&probe.root.join(rel), Coverage::Probed).ok()
}

/// The names the declarations `<keyword> <name>` of `text` introduce, one per line that starts with
/// the keyword (`package a.b;`, `namespace A.B {`, `namespace A.B;`), in file order.
pub(crate) fn declared(text: &str, keyword: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix(keyword)?;
            if !rest.starts_with(char::is_whitespace) {
                return None;
            }
            let mut parts = rest
                .trim_start()
                .split(|c: char| c.is_whitespace() || matches!(c, ';' | '{'));
            parts.next().filter(|name| !name.is_empty()).map(str::to_string)
        })
        .collect()
}
