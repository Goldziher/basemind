//! C# file-level module resolution.
//!
//! A `using` directive names a namespace, and a namespace is declared by the files that say
//! `namespace A.B`. The files that declare it are found by directory convention, then checked by
//! their declaration: for each ancestor directory of the importer, the directory the namespace path
//! maps to (with 0 to all of its leading segments dropped, since a project's root namespace is
//! usually not a directory), and the importer's own directory.
//!
//! - `using A.B;` is an edge to every indexed `.cs` file that declares `A.B`.
//! - `using static A.B.T;` names a type: the files declaring `A.B`, narrowed to `T.cs` when there is
//!   one. `using X = A.B.T;` is resolved the same way as `using A.B.T;`, as a namespace first and as
//!   a type otherwise. `global using` is a plain `using`.
//! - A file sees the other files of its own namespace without a `using`: one edge to each, for every
//!   `namespace` the importer declares (block or file-scoped; a block nested in another is its own
//!   name only).
//! - A name under `System`, `Microsoft` or `Windows` is external. A name sharing its first segment
//!   with a namespace the importer declares and matching no file is unresolved; any other is
//!   external.
//!
//! Directories and the files read are recorded as probes, so adding, removing or editing one
//! re-stitches the importer.

use ahash::{AHashMap, AHashSet};

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_decl::{DirListings, ancestors, declared, read_source};
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join, parent_dir};

/// Top-level namespaces of the platform libraries.
const FRAMEWORK_NAMESPACES: [&str; 3] = ["System", "Microsoft", "Windows"];

/// A `using` directive: the name it imports and whether it is `using static`.
#[derive(Debug, PartialEq, Eq)]
struct Using {
    name: String,
    is_static: bool,
}

/// Resolves the `using` directives of C# files.
#[derive(Default)]
pub struct CSharpNamespaces {
    dirs: DirListings,
    /// File -> the namespaces it declares.
    declared: AHashMap<String, Vec<String>>,
}

impl CSharpNamespaces {
    pub(crate) fn resolve(&mut self, probe: &mut Probe<'_>, importer: &str, imports: &[Import]) -> Vec<ModuleImport> {
        let importer_dir = parent_dir(importer);
        let own = read_source(probe, importer).map_or_else(Vec::new, |text| declared(&text, "namespace"));
        let mut out = Vec::new();
        for namespace in &own {
            let siblings: Vec<String> = self
                .namespace_files(probe, importer_dir, namespace)
                .into_iter()
                .filter(|file| file != importer)
                .collect();
            if !siblings.is_empty() {
                out.push(ModuleImport {
                    anchor: 0,
                    specifier: format!("namespace {namespace}"),
                    target: ModuleTarget::Files(siblings),
                    kind: EdgeKinds::IMPORT,
                });
            }
        }
        for import in imports {
            let Some(using) = parse_using(&import.raw) else {
                continue;
            };
            let target = self.resolve_using(probe, importer_dir, &own, &using);
            out.push(ModuleImport {
                anchor: import.start_byte,
                specifier: using.name,
                target,
                kind: EdgeKinds::IMPORT,
            });
        }
        out
    }

    fn resolve_using(
        &mut self,
        probe: &mut Probe<'_>,
        importer_dir: &str,
        own: &[String],
        using: &Using,
    ) -> ModuleTarget {
        let first = using.name.split('.').next().unwrap_or_default();
        let shares_root = own.iter().any(|namespace| namespace.split('.').next() == Some(first));
        if FRAMEWORK_NAMESPACES.contains(&first) && !shares_root {
            return ModuleTarget::External;
        }
        let files = self.using_files(probe, importer_dir, using);
        if !files.is_empty() {
            ModuleTarget::Files(files)
        } else if shares_root {
            ModuleTarget::Unresolved
        } else {
            ModuleTarget::External
        }
    }

    fn using_files(&mut self, probe: &mut Probe<'_>, importer_dir: &str, using: &Using) -> Vec<String> {
        let Some((namespace, type_name)) = using.name.rsplit_once('.') else {
            return if using.is_static {
                Vec::new()
            } else {
                self.namespace_files(probe, importer_dir, &using.name)
            };
        };
        if !using.is_static {
            let files = self.namespace_files(probe, importer_dir, &using.name);
            if !files.is_empty() {
                return files;
            }
        }
        let files = self.namespace_files(probe, importer_dir, namespace);
        let named: Vec<String> = files
            .iter()
            .filter(|file| file_stem(file) == type_name)
            .cloned()
            .collect();
        if !named.is_empty() || !using.is_static {
            named
        } else {
            files
        }
    }

    /// The indexed `.cs` files that declare `namespace`, in path order.
    fn namespace_files(&mut self, probe: &mut Probe<'_>, importer_dir: &str, namespace: &str) -> Vec<String> {
        let segments: Vec<&str> = namespace.split('.').collect();
        let mut dirs: Vec<String> = vec![importer_dir.to_string()];
        let mut seen: AHashSet<String> = dirs.iter().cloned().collect();
        for ancestor in ancestors(importer_dir) {
            for dropped in 0..segments.len() {
                let dir = join(ancestor, &segments[dropped..].join("/"));
                if seen.insert(dir.clone()) {
                    dirs.push(dir);
                }
            }
        }
        let mut out = Vec::new();
        for dir in &dirs {
            for file in self.dirs.files(probe, dir, ".cs") {
                if self.declares(probe, &file, namespace) {
                    out.push(file);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn declares(&mut self, probe: &mut Probe<'_>, file: &str, namespace: &str) -> bool {
        probe.record(file);
        let names = self.declared.entry(file.to_string()).or_insert_with_key(|file| {
            read_source(probe, file).map_or_else(Vec::new, |text| declared(&text, "namespace"))
        });
        names.iter().any(|name| name == namespace)
    }
}

/// The file name of `rel` without its extension.
fn file_stem(rel: &str) -> &str {
    let name = rel.rsplit_once('/').map_or(rel, |(_, name)| name);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// The directive in `raw` (`using A.B;`, `global using static A.B.T;`, `using X = A.B.T;`), or `None`
/// for text that is not a directive naming a dotted identifier.
fn parse_using(raw: &str) -> Option<Using> {
    let mut words = raw.trim().trim_end_matches(';').split_whitespace().peekable();
    if words.peek() == Some(&"global") {
        words.next();
    }
    if words.next()? != "using" {
        return None;
    }
    let is_static = words.peek() == Some(&"static");
    if is_static {
        words.next();
    }
    let rest: String = words.collect();
    let name = rest.rsplit_once('=').map_or(rest.as_str(), |(_, target)| target);
    let name = name.strip_prefix("global::").unwrap_or(name);
    let valid = !name.is_empty()
        && name
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'));
    valid.then(|| Using {
        name: name.to_string(),
        is_static,
    })
}

#[cfg(test)]
#[path = "module_csharp_tests.rs"]
mod tests;
