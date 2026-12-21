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

use std::sync::Arc;

use ahash::{AHashMap, AHashSet};

use crate::extract::{FileMapL1, SymbolKind};
use crate::index::keys::EdgeKinds;
use crate::intel::model::FileResolvedRefs;
use crate::intel::module_import_join::ExportCache;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, parent_dir};
use crate::intel::module_terraform::directory_join::Join;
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
        let mut declared: AHashSet<String> = AHashSet::new();
        let mut in_a_namespace = false;
        for symbol in &l1.symbols {
            // Only a file-scope declaration answers an import: a method or field sharing the
            // imported name would otherwise link a file that declares no such name.
            if imported_declaration(symbol.kind) {
                declared.insert(symbol.name.clone());
            }
            if symbol.kind != SymbolKind::Module {
                continue;
            }
            for namespace in namespace_names(symbol) {
                in_a_namespace = true;
                self.files_by_namespace
                    .entry(namespace)
                    .or_default()
                    .push(rel.to_string());
            }
        }
        // `declares` is only asked of a file `files_in` returned, so the names of a file that
        // declares no namespace can never be read: keeping them would hold every symbol name of
        // such a file for as long as the index lives.
        if in_a_namespace && !declared.is_empty() {
            declared.shrink_to_fit();
            self.declared.insert(rel.to_string(), declared);
        }
    }

    /// Files whose declared names the index keeps, for the tests that pin what it retains.
    #[cfg(test)]
    pub(crate) fn declared_file_count(&self) -> usize {
        self.declared.len()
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
        self.files_by_namespace.get(namespace).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether `file` declares `name`.
    fn declares(&self, file: &str, name: &str) -> bool {
        self.declared.get(file).is_some_and(|names| names.contains(name))
    }

    /// An index of `(path, namespace, symbols)` rows, for the resolver tests. The symbols are the
    /// file-scope declarations an import narrows to.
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

/// Whether a declaration can be what a namespace import names: a type (class, interface, struct,
/// enum, trait, alias, nested namespace), or the file-scope function or constant a Kotlin/Scala
/// import also names directly. A method, field, variable or constructor is a member of a type, so a
/// member sharing the imported name must not make its file the declaration's.
fn imported_declaration(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class
            | SymbolKind::Interface
            | SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Trait
            | SymbolKind::Type
            | SymbolKind::Namespace
            | SymbolKind::Function
            | SymbolKind::Const
    )
}

/// The namespace index of one store, built once per index generation: an incremental pass reuses
/// the index a full pass built instead of re-reading every C#/Kotlin/Scala/PHP outline.
#[derive(Debug, Default)]
pub(crate) struct NamespaceCache {
    built: std::sync::Mutex<Option<(u64, Arc<NamespaceIndex>)>>,
}

impl NamespaceCache {
    /// The index for `generation` (the file map's scan generation), built when the cached one
    /// describes an older generation.
    pub(crate) fn get_or_build(&self, generation: u64, build: impl FnOnce() -> NamespaceIndex) -> Arc<NamespaceIndex> {
        let mut built = self.built.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some((at, index)) = built.as_ref()
            && *at == generation
        {
            return Arc::clone(index);
        }
        let index = Arc::new(build());
        *built = Some((generation, Arc::clone(&index)));
        index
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
    let deepest = if last_is_type {
        parts.len().saturating_sub(1)
    } else {
        parts.len()
    };
    let mut saw_namespace = false;
    for len in (1..=deepest).rev() {
        let namespace = parts[..len].join(&separator.to_string());
        let files = namespaces.files_in(&namespace);
        if files.is_empty() {
            continue;
        }
        saw_namespace = true;
        // The directory, not the file: a file added beside a declaring one joins the namespace and
        // must re-stitch this importer, which `importers_probing`'s ancestor lookup reaches.
        for file in files {
            probe.record(parent_dir(file));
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
pub struct CSharpNamespaces {
    /// What the files a `using` alias reaches export, for [`Self::join`].
    exports: ExportCache,
}

impl CSharpNamespaces {
    /// Bind the names the `using` aliases of `importer` (`refs`) bring in, and the uses of them, to
    /// the types of the files `resolved` (what [`Self::resolve`] returned) maps them to, and the uses
    /// of a `using Ns;` that name one type of the namespace.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        resolved: &[ModuleImport],
        refs: &FileResolvedRefs,
    ) -> Join {
        self.exports.join_with_modules(store, probe, importer, resolved, refs)
    }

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
                let target =
                    namespace_target(probe, namespaces, &parts, '.', is_static).unwrap_or(ModuleTarget::External);
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: parts.join("."),
                    target,
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }
}

/// The namespace a plain `using Foo.Bar;` imports whole, as its dotted specifier: `None` for an alias
/// (`using F = A.B;`), a `static` using, which imports the members of a type, and a directive no
/// namespace name can be read from.
#[cfg(feature = "code-intel-stack")]
pub(crate) fn using_namespace(raw: &str) -> Option<String> {
    let (parts, is_static) = using_parts(raw)?;
    let code = raw.split("//").next().unwrap_or_default();
    (!is_static && !code.contains('=')).then(|| parts.join("."))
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
    let parts: Vec<String> = rest
        .split('.')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    (!parts.is_empty()).then_some((parts, is_static))
}

/// Kotlin `import` resolution.
#[derive(Debug, Default)]
pub struct KotlinNamespaces {
    /// What the files an `import` reaches export, for [`Self::join`].
    exports: ExportCache,
}

impl KotlinNamespaces {
    /// Bind the names the `import`s of `importer` (`refs`) bring in, and the uses of them, to the
    /// top-level declarations of the files `resolved` (what [`Self::resolve`] returned) maps them to,
    /// and the uses of a wildcard import (`import a.b.*`) that name one declaration of the package.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        resolved: &[ModuleImport],
        refs: &FileResolvedRefs,
    ) -> Join {
        self.exports.join_with_modules(store, probe, importer, resolved, refs)
    }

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
pub struct ScalaNamespaces {
    /// What the files an `import` reaches export, for [`Self::join`].
    exports: ExportCache,
}

impl ScalaNamespaces {
    /// Bind the names the `import`s of `importer` (`refs`) bring in to the top-level types of the
    /// files `resolved` (what [`Self::resolve`] returned) maps them to, and the uses of a wildcard
    /// import that name one type of the package.
    pub(crate) fn join(
        &mut self,
        store: &Store,
        probe: &mut Probe<'_>,
        importer: &str,
        resolved: &[ModuleImport],
        refs: &FileResolvedRefs,
    ) -> Join {
        self.exports.join_with_modules(store, probe, importer, resolved, refs)
    }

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
            let target =
                namespace_target(probe, namespaces, &parts, separator, last_is_type).unwrap_or(ModuleTarget::External);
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
pub(crate) fn kotlin_specifiers(raw: &str) -> Vec<ParsedImport> {
    let Some(rest) = raw.trim().strip_prefix("import") else {
        return Vec::new();
    };
    let rest = rest.trim().split(" as ").next().unwrap_or("").trim();
    let (rest, wildcard) = match rest.strip_suffix(".*") {
        Some(rest) => (rest, true),
        None => (rest, false),
    };
    let parts: Vec<String> = rest
        .split('.')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    (!parts.is_empty()).then_some((parts, !wildcard)).into_iter().collect()
}

/// The dotted parts of each Scala import, expanding a group (`import a.b.{C, D._}`).
pub(crate) fn scala_specifiers(raw: &str) -> Vec<ParsedImport> {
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
    if matches!(path, "_" | "*") {
        return (Vec::new(), true);
    }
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
        CSharpNamespaces::default()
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
            &[
                "using Acme.Shapes;",
                "using Acme.Gone;",
                "using static Acme.Shapes.Circle;",
            ],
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
    fn a_csharp_using_alias_resolves_under_the_dotted_path_the_import_binding_names() {
        let index = NamespaceIndex::from_rows(&[("src/Circle.cs", "Acme.Shapes", &["Circle"])]);
        let indexed: AHashSet<String> = ["src/Circle.cs".to_string()].into_iter().collect();
        let lookup = |rel: &str| indexed.contains(rel);
        let mut probes = ProbeSet::default();
        let resolved = CSharpNamespaces::default().resolve(
            &mut Probe {
                root: Path::new("."),
                indexed: &lookup,
                probes: &mut probes,
            },
            &index,
            "b.cs",
            &[import("using Round = Acme.Shapes.Circle;")],
        );
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].specifier, "Acme.Shapes.Circle");
        assert_eq!(resolved[0].target, files(&["src/Circle.cs"]));
    }

    #[test]
    fn a_kotlin_import_picks_the_file_declaring_the_name() {
        let index = NamespaceIndex::from_rows(&[
            ("app/A.kt", "com.acme.shapes", &["Circle"]),
            ("app/B.kt", "com.acme.shapes", &["Base"]),
        ]);
        let mut probes = ProbeSet::default();
        let lookup = |rel: &str| rel.starts_with("app/");
        let imports = [
            import("import com.acme.shapes.Circle"),
            import("import com.acme.shapes.*"),
        ];
        let mut resolver = KotlinNamespaces::default();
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
        let mut resolver = ScalaNamespaces::default();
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

    fn symbol(name: &str, kind: SymbolKind) -> crate::extract::Symbol {
        crate::extract::Symbol {
            name: name.to_string(),
            kind,
            start_byte: 0,
            end_byte: 1,
            start_row: 0,
            start_col: 0,
            signature: None,
            decorators: Vec::new(),
            scope: Default::default(),
        }
    }

    fn outline(language: &str, symbols: Vec<crate::extract::Symbol>) -> FileMapL1 {
        FileMapL1 {
            schema_ver: crate::extract::SCHEMA_VER,
            language: language.to_string(),
            size_bytes: 0,
            had_errors: false,
            error_count: 0,
            symbols,
            imports: Vec::new(),
            implementations: Vec::new(),
            rationale: Vec::new(),
            extract_epoch: crate::extract::EXTRACT_EPOCH,
        }
    }

    #[test]
    fn a_member_sharing_the_imported_name_is_not_the_type() {
        let mut index = NamespaceIndex::default();
        index.add_file(
            "src/Shape.cs",
            &outline(
                "csharp",
                vec![
                    symbol("Acme.Shapes", SymbolKind::Module),
                    symbol("Shape", SymbolKind::Class),
                ],
            ),
        );
        index.add_file(
            "src/Factory.cs",
            &outline(
                "csharp",
                vec![
                    symbol("Acme.Shapes", SymbolKind::Module),
                    symbol("Shape", SymbolKind::Method),
                ],
            ),
        );
        let index = index.finish();
        let targets = resolve_csharp(
            &index,
            &["src/Shape.cs", "src/Factory.cs"],
            &["using static Acme.Shapes.Shape;"],
        );
        assert_eq!(
            targets,
            [files(&["src/Shape.cs"])],
            "the method named Shape makes its file no importer of the type"
        );
    }

    #[test]
    fn a_top_level_function_is_still_a_narrowing_target() {
        let mut index = NamespaceIndex::default();
        index.add_file(
            "app/Util.kt",
            &outline(
                "kotlin",
                vec![
                    symbol("com.acme", SymbolKind::Module),
                    symbol("helper", SymbolKind::Function),
                ],
            ),
        );
        let index = index.finish();
        let mut probes = ProbeSet::default();
        let lookup = |rel: &str| rel == "app/Util.kt";
        let targets: Vec<ModuleTarget> = KotlinNamespaces::default()
            .resolve(
                &mut Probe {
                    root: Path::new("."),
                    indexed: &lookup,
                    probes: &mut probes,
                },
                &index,
                "app/Other.kt",
                &[import("import com.acme.helper")],
            )
            .into_iter()
            .map(|import| import.target)
            .collect();
        assert_eq!(
            targets,
            [files(&["app/Util.kt"])],
            "a Kotlin import names a function directly"
        );
    }

    #[test]
    fn the_declaring_files_directory_is_the_probe_so_an_added_file_restiches() {
        let index = NamespaceIndex::from_rows(&[("src/Shape.cs", "Acme.Shapes", &["Shape"])]);
        let mut probes = ProbeSet::default();
        let mut probe = Probe {
            root: Path::new("."),
            indexed: &|_| true,
            probes: &mut probes,
        };
        let parts = vec!["Acme".to_string(), "Shapes".to_string()];
        assert!(matches!(
            namespace_target(&mut probe, &index, &parts, '.', false),
            Some(ModuleTarget::Files(_))
        ));
        assert!(
            probes.contains("src"),
            "a file added beside Shape.cs reaches the importer"
        );
        assert!(
            !probes.contains("src/Shape.cs"),
            "the file itself proves nothing about a new one"
        );
    }

    #[test]
    fn the_namespace_index_is_built_once_per_generation() {
        let cache = NamespaceCache::default();
        let builds = std::cell::Cell::new(0);
        let build = || {
            builds.set(builds.get() + 1);
            NamespaceIndex::default()
        };
        let first = cache.get_or_build(7, build);
        let again = cache.get_or_build(7, build);
        assert_eq!(builds.get(), 1, "the same generation reuses the index");
        assert!(Arc::ptr_eq(&first, &again));
        let _ = cache.get_or_build(8, build);
        assert_eq!(builds.get(), 2, "a new generation rebuilds it");
    }

    #[test]
    fn the_names_of_a_file_that_declares_no_namespace_are_not_kept() {
        let mut index = NamespaceIndex::default();
        index.add_file(
            "src/Shape.cs",
            &outline(
                "csharp",
                vec![
                    symbol("Acme.Shapes", SymbolKind::Module),
                    symbol("Shape", SymbolKind::Class),
                ],
            ),
        );
        index.add_file(
            "src/Loose.cs",
            &outline("csharp", vec![symbol("Loose", SymbolKind::Class)]),
        );
        index.add_file(
            "src/Empty.cs",
            &outline("csharp", vec![symbol("Acme.Empty", SymbolKind::Module)]),
        );
        let index = index.finish();
        assert_eq!(
            index.declared_file_count(),
            1,
            "only a file a namespace names keeps its names"
        );
        assert!(index.declares("src/Shape.cs", "Shape"));
        assert!(!index.declares("src/Loose.cs", "Loose"));
        assert_eq!(index.files_in("Acme.Empty"), ["src/Empty.cs".to_string()]);
        assert!(!index.declares("src/Empty.cs", "Shape"));
    }

    #[test]
    fn a_namespace_language_is_covered() {
        for language in ["csharp", "kotlin", "scala", "php"] {
            assert!(NamespaceIndex::covers(language), "{language}");
        }
        assert!(!NamespaceIndex::covers("swift"));
    }
}
