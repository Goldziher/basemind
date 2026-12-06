//! C#, Kotlin and Scala file-level import resolution over an index of the L1 namespace rows.
//!
//! These grammars name a namespace (C# `using Foo.Bar;`), a package (Kotlin `import a.b.C`, Scala
//! `import a.b.C`) rather than a file path, so a resolver cannot compute the target from the
//! specifier alone. The stitch builds one [`NamespaceIndex`] from every indexed file's L1
//! `namespace` / `package` symbol and hands it to each resolver; an import resolves to the files
//! declaring that namespace, narrowed to the file declaring the imported type when the type is
//! known. A specifier whose namespace no indexed file declares is a library import (external), not
//! a missing repository file.
//!
//! The target file's directory is recorded as a probe, so adding a file to the namespace re-stitches
//! the importer through `IndexView::importers_probing`'s ancestor lookup.

use ahash::{AHashMap, AHashSet};

use crate::extract::{FileMapL1, SymbolKind};
use crate::index::keys::EdgeKinds;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe};
use crate::store::Store;

/// The L1 `namespace` / `package` rows of every indexed file, by namespace and by file.
#[derive(Debug, Default)]
pub struct NamespaceIndex {
    /// Namespace -> the files declaring it, sorted.
    files_by_namespace: AHashMap<String, Vec<String>>,
    /// File -> every name it declares, so an import can pick the file holding the type.
    declared: AHashMap<String, AHashSet<String>>,
}

impl NamespaceIndex {
    /// Whether `language`'s imports are resolved against this index.
    pub(crate) fn covers(language: &str) -> bool {
        matches!(language, "csharp" | "kotlin" | "scala" | "php")
    }

    /// Build the index from every indexed file of a namespace language, reading its L1 outline.
    /// A file whose outline is unreadable contributes nothing; it is no reason to fail the pass.
    pub(crate) fn build(store: &Store) -> Self {
        let mut index = Self::default();
        for (path, entry) in &store.index.files {
            if !Self::covers(&entry.language) {
                continue;
            }
            let Some(rel) = path.as_str() else { continue };
            let l1 = match store.read_l1_by_hex(&entry.hash_hex) {
                Ok(Some(l1)) => l1,
                Ok(None) => continue,
                Err(error) => {
                    tracing::debug!(file = rel, %error, "namespace index: outline unreadable — skipping");
                    continue;
                }
            };
            index.add_file(rel, &l1);
        }
        index.finish()
    }

    fn add_file(&mut self, rel: &str, l1: &FileMapL1) {
        let declared = self.declared.entry(rel.to_string()).or_default();
        for symbol in &l1.symbols {
            declared.insert(symbol.name.clone());
            if symbol.kind != SymbolKind::Module {
                continue;
            }
            for namespace in namespace_names(symbol) {
                self.files_by_namespace
                    .entry(namespace)
                    .or_default()
                    .push(rel.to_string());
            }
        }
    }

    fn finish(mut self) -> Self {
        for files in self.files_by_namespace.values_mut() {
            files.sort_unstable();
            files.dedup();
            files.shrink_to_fit();
        }
        self.files_by_namespace.shrink_to_fit();
        self
    }

    /// The files declaring `namespace`, or none.
    fn files_in(&self, namespace: &str) -> &[String] {
        self.files_by_namespace
            .get(namespace)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Whether `file` declares `name`.
    fn declares(&self, file: &str, name: &str) -> bool {
        self.declared.get(file).is_some_and(|names| names.contains(name))
    }

    /// An index of `(path, namespace, symbols)` rows, for the resolver tests.
    #[cfg(test)]
    pub(crate) fn from_rows(rows: &[(&str, &str, &[&str])]) -> Self {
        let mut index = Self::default();
        for (path, namespace, symbols) in rows {
            index
                .files_by_namespace
                .entry((*namespace).to_string())
                .or_default()
                .push((*path).to_string());
            let declared = index.declared.entry((*path).to_string()).or_default();
            for symbol in *symbols {
                declared.insert((*symbol).to_string());
            }
        }
        index.finish()
    }
}

/// The names a namespace declaration row carries: its own name and, for a nested declaration, the
/// qualified name the extractor built.
fn namespace_names(symbol: &crate::extract::Symbol) -> Vec<String> {
    let mut names = vec![symbol.name.clone()];
    if let Some(qualified) = &symbol.scope.qualified_name
        && qualified != &symbol.name
    {
        names.push(qualified.clone());
    }
    names
}

/// The files `parts` name: the longest namespace prefix an indexed file declares, narrowed to the
/// file declaring the type after it. `None` when no prefix is a repository namespace.
pub(crate) fn namespace_target(
    probe: &mut Probe<'_>,
    namespaces: &NamespaceIndex,
    parts: &[String],
    separator: char,
    last_is_type: bool,
) -> Option<ModuleTarget> {
    if parts.is_empty() {
        return None;
    }
    // A class import always names a type in the last segment: the namespace is a strict prefix.
    // A C# `using Foo.Bar;` may name either, so its last segment is tried as a namespace too.
    let deepest = if last_is_type { parts.len().saturating_sub(1) } else { parts.len() };
    let mut saw_namespace = false;
    for len in (1..=deepest).rev() {
        let namespace = parts[..len].join(&separator.to_string());
        let files = namespaces.files_in(&namespace);
        if files.is_empty() {
            continue;
        }
        saw_namespace = true;
        for file in files {
            probe.record(file);
        }
        let Some(symbol) = parts.get(len) else {
            return Some(ModuleTarget::Files(files.to_vec()));
        };
        let hits: Vec<String> = files
            .iter()
            .filter(|file| namespaces.declares(file, symbol))
            .cloned()
            .collect();
        if !hits.is_empty() {
            return Some(ModuleTarget::Files(hits));
        }
    }
    saw_namespace.then_some(ModuleTarget::Unresolved)
}

/// C# `using` resolution.
#[derive(Debug, Default)]
pub struct CSharpNamespaces;

impl CSharpNamespaces {
    pub(crate) fn resolve(
        &mut self,
        probe: &mut Probe<'_>,
        namespaces: &NamespaceIndex,
        _importer: &str,
        imports: &[crate::extract::Import],
    ) -> Vec<ModuleImport> {
        imports
            .iter()
            .filter_map(|import| {
                let (parts, is_static) = using_parts(&import.raw)?;
                let target = namespace_target(probe, namespaces, &parts, '.', is_static)
                    .unwrap_or(ModuleTarget::External);
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: import.raw.clone(),
                    target,
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }
}

/// The dotted parts of a `using` directive, and whether it is `static`.
fn using_parts(raw: &str) -> Option<(Vec<String>, bool)> {
    let line = raw.split("//").next().unwrap_or("").trim();
    let line = line.strip_prefix("global ").unwrap_or(line);
    let rest = line.strip_prefix("using")?.trim();
    let rest = rest.strip_suffix(';').unwrap_or(rest).trim();
    if rest.contains('{') || rest.starts_with('(') {
        return None;
    }
    let rest = match rest.split_once('=') {
        Some((_, target)) => target.trim(),
        None => rest,
    };
    let (rest, is_static) = match rest.strip_prefix("static ") {
        Some(rest) => (rest.trim(), true),
        None => (rest, false),
    };
    let parts: Vec<String> = rest.split('.').map(str::trim).filter(|part| !part.is_empty()).map(str::to_string).collect();
    (!parts.is_empty()).then_some((parts, is_static))
}

/// Kotlin `import` resolution.
#[derive(Debug, Default)]
pub struct KotlinNamespaces;

impl KotlinNamespaces {
    pub(crate) fn resolve(
        &mut self,
        probe: &mut Probe<'_>,
        namespaces: &NamespaceIndex,
        _importer: &str,
        imports: &[crate::extract::Import],
    ) -> Vec<ModuleImport> {
        specifier_imports(probe, namespaces, imports, kotlin_specifiers, '.')
    }
}

/// Scala `import` resolution.
#[derive(Debug, Default)]
pub struct ScalaNamespaces;

impl ScalaNamespaces {
    pub(crate) fn resolve(
        &mut self,
        probe: &mut Probe<'_>,
        namespaces: &NamespaceIndex,
        _importer: &str,
        imports: &[crate::extract::Import],
    ) -> Vec<ModuleImport> {
        specifier_imports(probe, namespaces, imports, scala_specifiers, '.')
    }
}

/// An import's dotted parts and whether its last segment names a declaration.
type ParsedImport = (Vec<String>, bool);

/// Fold one language's parsed imports into `ModuleImport`s.
fn specifier_imports(
    probe: &mut Probe<'_>,
    namespaces: &NamespaceIndex,
    imports: &[crate::extract::Import],
    parse: fn(&str) -> Vec<ParsedImport>,
    separator: char,
) -> Vec<ModuleImport> {
    let mut out = Vec::new();
    for import in imports {
        for (parts, last_is_type) in parse(&import.raw) {
            let specifier = parts.join(&separator.to_string());
            let target = namespace_target(probe, namespaces, &parts, separator, last_is_type)
                .unwrap_or(ModuleTarget::External);
            out.push(ModuleImport {
                anchor: import.start_byte,
                specifier,
                target,
                kind: EdgeKinds::IMPORT,
            });
        }
    }
    out
}

/// The dotted parts of a Kotlin import and whether its last segment names a declaration: a `.*`
/// import names the package itself.
fn kotlin_specifiers(raw: &str) -> Vec<ParsedImport> {
    let Some(rest) = raw.trim().strip_prefix("import") else {
        return Vec::new();
    };
    let rest = rest.trim().split(" as ").next().unwrap_or("").trim();
    let (rest, wildcard) = match rest.strip_suffix(".*") {
        Some(rest) => (rest, true),
        None => (rest, false),
    };
    let parts: Vec<String> = rest.split('.').map(str::trim).filter(|part| !part.is_empty()).map(str::to_string).collect();
    (!parts.is_empty()).then_some((parts, !wildcard)).into_iter().collect()
}

/// The dotted parts of each Scala import, expanding a group (`import a.b.{C, D._}`).
fn scala_specifiers(raw: &str) -> Vec<ParsedImport> {
    let Some(rest) = raw.trim().strip_prefix("import") else {
        return Vec::new();
    };
    let rest = rest.trim();
    let mut out = Vec::new();
    match rest.split_once('{') {
        Some((base, group)) => {
            let base: Vec<String> = dotted(base).0;
            for item in group.trim_end_matches('}').split(',') {
                let item = item.trim().split(" as ").next().unwrap_or("").trim();
                let item = item.split("=>").next().unwrap_or("").trim();
                let (item_parts, wildcard) = dotted(item);
                let mut parts = base.clone();
                parts.extend(item_parts);
                if !parts.is_empty() {
                    out.push((parts, !wildcard));
                }
            }
        }
        None => {
            let (parts, wildcard) = dotted(rest);
            if !parts.is_empty() {
                out.push((parts, !wildcard));
            }
        }
    }
    out
}

/// A dotted Scala path with its trailing wildcard removed, and a rename (`C => D`) taken from the
/// left; the flag says the path ended in a wildcard.
fn dotted(path: &str) -> (Vec<String>, bool) {
    let path = path.split(" as ").next().unwrap_or(path).trim();
    let (path, wildcard) = match path.strip_suffix("._").or_else(|| path.strip_suffix(".*")) {
        Some(path) => (path, true),
        None => (path, false),
    };
    let parts = path
        .split('.')
        .map(str::trim)
        .filter(|part| !part.is_empty() && *part != "_" && *part != "*")
        .map(str::to_string)
        .collect();
    (parts, wildcard)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ahash::AHashSet;

    use super::*;
    use crate::extract::Import;
    use crate::intel::resolver::ProbeSet;

    fn import(raw: &str) -> Import {
        Import {
            module: None,
            raw: raw.to_string(),
            start_byte: 0,
            end_byte: raw.len() as u32,
        }
    }

    fn resolve_csharp(index: &NamespaceIndex, indexed: &[&str], imprts: &[&str]) -> Vec<ModuleTarget> {
        let files: AHashSet<String> = indexed.iter().map(|file| file.to_string()).collect();
        let lookup = |rel: &str| files.contains(rel);
        let imports: Vec<Import> = imprts.iter().map(|raw| import(raw)).collect();
        let mut probes = ProbeSet::default();
        CSharpNamespaces
            .resolve(
                &mut Probe {
                    root: Path::new("."),
                    indexed: &lookup,
                    probes: &mut probes,
                },
                index,
                "b.cs",
                &imports,
            )
            .into_iter()
            .map(|import| import.target)
            .collect()
    }

    fn files(paths: &[&str]) -> ModuleTarget {
        ModuleTarget::Files(paths.iter().map(|path| (*path).to_string()).collect())
    }

    #[test]
    fn a_csharp_using_resolves_to_the_files_of_its_namespace() {
        let index = NamespaceIndex::from_rows(&[
            ("src/A.cs", "Acme.Shapes", &["Shape", "Circle"]),
            ("src/B.cs", "Acme.Shapes", &["Base"]),
        ]);
        let targets = resolve_csharp(
            &index,
            &["src/A.cs", "src/B.cs"],
            &["using Acme.Shapes;", "using Acme.Gone;", "using static Acme.Shapes.Circle;"],
        );
        assert_eq!(
            targets,
            [
                files(&["src/A.cs", "src/B.cs"]),
                ModuleTarget::External,
                files(&["src/A.cs"]),
            ]
        );
    }

    #[test]
    fn a_kotlin_import_picks_the_file_declaring_the_name() {
        let index = NamespaceIndex::from_rows(&[
            ("app/A.kt", "com.acme.shapes", &["Circle"]),
            ("app/B.kt", "com.acme.shapes", &["Base"]),
        ]);
        let mut probes = ProbeSet::default();
        let lookup = |rel: &str| rel.starts_with("app/");
        let imports = [import("import com.acme.shapes.Circle"), import("import com.acme.shapes.*")];
        let mut resolver = KotlinNamespaces;
        let targets: Vec<ModuleTarget> = resolver
            .resolve(
                &mut Probe {
                    root: Path::new("."),
                    indexed: &lookup,
                    probes: &mut probes,
                },
                &index,
                "app/B.kt",
                &imports,
            )
            .into_iter()
            .map(|import| import.target)
            .collect();
        assert_eq!(
            targets,
            [files(&["app/A.kt"]), files(&["app/A.kt", "app/B.kt"])],
            "a wildcard names the package, a type import picks its file"
        );
    }

    #[test]
    fn a_scala_group_import_expands_into_one_target_per_name() {
        let index = NamespaceIndex::from_rows(&[
            ("src/Circle.scala", "geometry.shapes", &["Circle"]),
            ("src/Base.scala", "geometry.shapes", &["Base"]),
        ]);
        let mut probes = ProbeSet::default();
        let lookup = |rel: &str| rel.starts_with("src/");
        let mut resolver = ScalaNamespaces;
        let targets: Vec<ModuleTarget> = resolver
            .resolve(
                &mut Probe {
                    root: Path::new("."),
                    indexed: &lookup,
                    probes: &mut probes,
                },
                &index,
                "src/Arc.scala",
                &[import("import geometry.shapes.{Circle, Base}")],
            )
            .into_iter()
            .map(|import| import.target)
            .collect();
        assert_eq!(targets, [files(&["src/Circle.scala"]), files(&["src/Base.scala"])]);
    }

    #[test]
    fn a_namespace_language_is_covered() {
        for language in ["csharp", "kotlin", "scala", "php"] {
            assert!(NamespaceIndex::covers(language), "{language}");
        }
        assert!(!NamespaceIndex::covers("swift"));
    }
}
