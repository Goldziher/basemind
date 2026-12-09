//! Java file-level module resolution.
//!
//! The importer's `package` declaration says where its source root is: the importer's directory
//! minus the package path. Each import is then looked up as `<root>/a/b/C.java` under that root, then
//! under the standard layout (`src/main/java`, `src/test/java`, `src` and the directory itself) of
//! every ancestor directory, nearest first.
//!
//! - `import a.b.C;` is one edge to `a/b/C.java`. A nested type (`import a.b.C.Inner;`) and a static
//!   member (`import static a.b.C.m;`, `import static a.b.C.*;`) fall back to shorter prefixes, so
//!   they reach the file of the enclosing top-level type.
//! - `import a.b.*;` is an edge to every indexed `.java` file of the package directory.
//! - A file in a package sees the other files of the package without an import: one edge from the
//!   importer to the `.java` files beside it, when it declares a package.
//! - A name under `java`, `javax`, `jdk` or `sun` is external. A name whose top-level package
//!   directory exists in the repository but holds no match is unresolved; any other is external.
//!
//! Directories and candidate files are recorded as probes, so adding or removing one re-stitches the
//! importer. Packages are located by directory convention; a package spread over directories that do
//! not mirror its name is not found.

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_decl::{DirListings, ancestors, declared, read_source};
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join, parent_dir};

/// Standard source directories under a project directory.
const SOURCE_DIRS: [&str; 4] = ["src/main/java", "src/test/java", "src", ""];

/// Top-level packages of the JDK.
const JDK_PACKAGES: [&str; 4] = ["java", "javax", "jdk", "sun"];

/// Resolves the `import` declarations of Java files.
#[derive(Default)]
pub struct JavaPackages {
    dirs: DirListings,
}

impl JavaPackages {
    pub(crate) fn resolve(&mut self, probe: &mut Probe<'_>, importer: &str, imports: &[Import]) -> Vec<ModuleImport> {
        let importer_dir = parent_dir(importer);
        let package = read_source(probe, importer).and_then(|text| declared(&text, "package").into_iter().next());
        let roots = source_roots(importer_dir, package.as_deref());
        let mut out = Vec::new();
        if let Some(package) = &package {
            let siblings: Vec<String> = self
                .dirs
                .files(probe, importer_dir, ".java")
                .into_iter()
                .filter(|file| file != importer)
                .collect();
            if !siblings.is_empty() {
                out.push(ModuleImport {
                    anchor: 0,
                    specifier: format!("package {package}"),
                    target: ModuleTarget::Files(siblings),
                    kind: EdgeKinds::PACKAGE,
                });
            }
        }
        for import in imports {
            let Some(module) = import.module.as_deref().filter(|module| !module.is_empty()) else {
                continue;
            };
            out.push(ModuleImport {
                anchor: import.start_byte,
                specifier: module.to_string(),
                target: self.resolve_import(probe, &roots, module, is_wildcard(&import.raw)),
                kind: EdgeKinds::IMPORT,
            });
        }
        out
    }

    fn resolve_import(
        &mut self,
        probe: &mut Probe<'_>,
        roots: &[String],
        module: &str,
        wildcard: bool,
    ) -> ModuleTarget {
        let segments: Vec<&str> = module.split('.').collect();
        if JDK_PACKAGES.contains(&segments[0]) {
            return ModuleTarget::External;
        }
        if wildcard {
            let package = segments.join("/");
            for root in roots {
                let files = self.dirs.files(probe, &join(root, &package), ".java");
                if !files.is_empty() {
                    return ModuleTarget::Files(files);
                }
            }
        }
        for len in (1..=segments.len()).rev() {
            let (package, class) = segments[..len].split_at(len - 1);
            let rel = join(&package.join("/"), &format!("{}.java", class[0]));
            for root in roots {
                let file = join(root, &rel);
                if probe.indexed(&file) {
                    return ModuleTarget::Files(vec![file]);
                }
            }
        }
        if roots
            .iter()
            .any(|root| self.dirs.exists(probe, &join(root, segments[0])))
        {
            ModuleTarget::Unresolved
        } else {
            ModuleTarget::External
        }
    }
}

/// Whether the import declaration names every type of a package or class (`import a.b.*;`).
fn is_wildcard(raw: &str) -> bool {
    raw.trim_end().trim_end_matches(';').trim_end().ends_with('*')
}

/// The directories an importer's imports are looked up under, most specific first: the source root
/// its package declaration implies, then the standard layout under each ancestor directory.
fn source_roots(importer_dir: &str, package: Option<&str>) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    if let Some(root) = package.and_then(|package| declared_root(importer_dir, package)) {
        roots.push(root);
    }
    for ancestor in ancestors(importer_dir) {
        for source in SOURCE_DIRS {
            let root = join(ancestor, source);
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots
}

/// The directory `importer_dir` sits under once the package path is removed, or `None` when the
/// directory does not end with the package path.
fn declared_root(importer_dir: &str, package: &str) -> Option<String> {
    let path = package.replace('.', "/");
    if importer_dir == path {
        return Some(String::new());
    }
    importer_dir.strip_suffix(&path)?.strip_suffix('/').map(str::to_string)
}

#[cfg(test)]
#[path = "module_java_tests.rs"]
mod tests;
