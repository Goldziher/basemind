//! Per-language module-specifier resolution: map an `ImportEdge` to the repo-relative target
//! file that satisfies it.
//!
//! The cross-file stitch ([`crate::intel::xfile`]) resolves an importer's module specifier to a
//! target file, then joins the imported name against that file's exports. Historically the resolve
//! step was hardcoded to JS/TS via [`oxc_resolver`]. This module generalizes that step behind a
//! `SpecifierResolver` chosen by the importer's language, so Python and Java imports can resolve
//! to their target files too.
//!
//! Each variant is feature-gated to the backend it needs:
//!
//! - [`SpecifierResolver::Js`] (feature `code-intel-js`) — Node/tsconfig-style resolution via
//!   `oxc_resolver`. The single source of truth for the oxc config the whole crate uses.
//! - [`SpecifierResolver::Python`] / [`SpecifierResolver::Java`] (feature `code-intel-stack`) —
//!   pure path-arithmetic resolvers over conventional package/source-root layouts. The stitch's
//!   Python resolver first asks a component the host installed (`module_seam`), then ty's module
//!   resolver when the core links it (`resolver_python_ty.rs`), then the path arithmetic.
//! - [`SpecifierResolver::Starlark`] (feature `code-intel-stack`) — the Bazel label of a `load()`
//!   names the file its symbols are defined in.
//!
//! All resolvers are conservative: an ambiguous or unrecognized specifier resolves to `None` rather
//! than a wrong guess. A miss simply leaves that import unstitched (the same fallback JS had for
//! non-JS files before this generalization).

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
use std::path::Path;
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
use std::sync::Arc;

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
use crate::intel::model::ImportEdge;
#[cfg(feature = "code-intel-stack")]
use crate::intel::resolver_io::{self, Coverage};
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
use crate::path::RelPath;
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub(crate) use fs_cache::FsProbeCache;

/// Every repo-relative path a resolver consulted while resolving one importer's imports: hit
/// targets, failed probe candidates, and the config files (`tsconfig.json`, `package.json`) it read.
///
/// This is the dependency set the incremental re-stitch is exact over: the importer's result can
/// only change when one of these paths is added, deleted or modified. Directories need no entry — a
/// directory appearing or vanishing is always a file in it appearing or vanishing, and the resolver
/// decides through the files it probes.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[derive(Default)]
pub struct ProbeSet(ahash::AHashSet<String>);

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
impl ProbeSet {
    pub(crate) fn insert_rel(&mut self, rel: &RelPath) {
        if let Some(path) = rel.as_str().filter(|p| !p.is_empty()) {
            self.0.insert(path.to_string());
        }
    }

    /// Record the directory `dir` as listed; `""` is the repository root, which
    /// [`Self::insert_rel`] does not record.
    pub(crate) fn insert_dir(&mut self, dir: &str) {
        self.0.insert(dir.to_string());
    }

    /// Record a component's probe paths verbatim: the candidate files and directory listings it
    /// tried. The wire reports paths the engine did not probe itself, so nothing here may
    /// normalise one away; a path no consumer queries is inert rather than wrong.
    #[cfg(feature = "code-intel-stack")]
    pub(crate) fn extend_paths(&mut self, paths: &[String]) {
        self.0.extend(paths.iter().cloned());
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The probes as sorted, distinct hashes — the rows `importers_by_probe` stores.
    pub(crate) fn hashes(&self) -> Vec<crate::index::keys::ProbeHash> {
        let mut hashes: Vec<_> = self.0.iter().map(|p| crate::index::keys::probe_hash(p)).collect();
        hashes.sort_unstable();
        hashes.dedup();
        hashes
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, rel: &str) -> bool {
        self.0.contains(rel)
    }
}

/// A per-language resolver for import module specifiers. Pick the variant with [`for_language`];
/// then call [`resolve`](SpecifierResolver::resolve) to map an `ImportEdge` to its target file.
///
/// The enum is `#[non_exhaustive]`-in-spirit through feature gates: which variants exist depends on
/// the enabled features, and a language with no compiled-in resolver yields `None` from
/// [`for_language`], so its imports are skipped by the stitch.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
pub enum SpecifierResolver {
    /// JavaScript/TypeScript (Node/tsconfig resolution via oxc). Feature `code-intel-js`. Boxed —
    /// the oxc `Resolver` it wraps dwarfs the unit-struct Python/Java variants, so an inline field
    /// would bloat every enum value when the stack variants are also compiled in (clippy
    /// `large_enum_variant`).
    #[cfg(feature = "code-intel-js")]
    Js(Box<js::JsResolver>),
    /// Python dotted / relative import resolution. Feature `code-intel-stack`.
    #[cfg(feature = "code-intel-stack")]
    Python(python::PythonResolver),
    /// Java fully-qualified-name resolution. Feature `code-intel-stack`.
    #[cfg(feature = "code-intel-stack")]
    Java(java::JavaResolver),
    /// Starlark `load()` label resolution. Feature `code-intel-stack`.
    #[cfg(feature = "code-intel-stack")]
    Starlark(crate::intel::module_starlark::StarlarkLabels),
    /// PHP fully-qualified names through PSR-4 and the namespace index. Feature `code-intel-php`.
    #[cfg(feature = "code-intel-php")]
    Php(php::PhpResolver),
    /// Ruby constants through the Zeitwerk autoload roots. Feature `code-intel-ruby`.
    #[cfg(feature = "code-intel-ruby")]
    Ruby(ruby::RubyResolver),
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
impl SpecifierResolver {
    /// Build the resolver for `language` (a TSLP pack name, e.g. `"typescript"`, `"python"`,
    /// `"java"`), or `None` if no resolver is compiled in for it. Building is cheap for the
    /// path-based resolvers; the JS variant constructs an `oxc_resolver` — hoist it out of the
    /// importer loop and reuse it across all importers of the same language.
    ///
    /// To merely ask *whether* a language is resolvable, use [`supports`](Self::supports): it
    /// answers without constructing anything.
    #[cfg(test)]
    pub(crate) fn for_language(language: &str) -> Option<Self> {
        Self::for_language_cached(language, &Arc::default())
    }

    /// [`for_language`](Self::for_language) over a probe cache shared with other resolvers: every
    /// path probe any of them makes reaches the file system once per cache.
    pub(crate) fn for_language_cached(language: &str, fs: &Arc<FsProbeCache>) -> Option<Self> {
        match language {
            #[cfg(feature = "code-intel-js")]
            "javascript" | "typescript" | "tsx" => Some(Self::Js(Box::new(js::JsResolver::new(Arc::clone(fs))))),
            #[cfg(feature = "code-intel-stack")]
            "python" => Some(Self::Python(python::PythonResolver::default().with_fs(Arc::clone(fs)))),
            #[cfg(feature = "code-intel-stack")]
            "java" => Some(Self::Java(java::JavaResolver::default().with_fs(Arc::clone(fs)))),
            #[cfg(feature = "code-intel-stack")]
            "starlark" => Some(Self::Starlark(Default::default())),
            #[cfg(feature = "code-intel-php")]
            "php" => Some(Self::Php(php::PhpResolver::default().with_fs(Arc::clone(fs)))),
            #[cfg(feature = "code-intel-ruby")]
            "ruby" => Some(Self::Ruby(ruby::RubyResolver::configured().with_fs(Arc::clone(fs)))),
            _ => None,
        }
    }

    /// The resolver the cross-file stitch uses for `language`: [`for_language`](Self::for_language),
    /// except that Python is built over the store so it can ask an installed component and, when the
    /// core links it, ty's module resolver over the indexed files. Build it once per worker of a
    /// stitch, like the JS resolver, over the stitch's shared probe cache `fs`.
    #[cfg_attr(
        not(feature = "code-intel-stack"),
        allow(unused_variables, reason = "only the Python arm reads the store")
    )]
    pub(crate) fn for_stitch(language: &str, store: &crate::store::Store, fs: &Arc<FsProbeCache>) -> Option<Self> {
        // The Python arm is the one that consults a component. It exists only with
        // `code-intel-stack`; a JS-only build has no Python resolver at all.
        #[cfg(feature = "code-intel-stack")]
        if language == "python" {
            return Some(Self::Python(python::PythonResolver::for_stitch(store, fs)));
        }
        #[cfg(feature = "code-intel-php")]
        if language == "php" {
            return Some(Self::Php(php::PhpResolver::for_stitch(store, fs)));
        }
        Self::for_language_cached(language, fs)
    }

    /// Whether `language` is resolved by the JS/TS resolver.
    #[cfg(feature = "code-intel-js")]
    pub(crate) fn is_js(language: &str) -> bool {
        matches!(language, "javascript" | "typescript" | "tsx")
    }

    /// Whether a resolver is compiled in for `language` — the capability check, with no resolver
    /// construction. The incremental pass tests this once per indexed file, so it must stay free.
    pub(crate) fn supports(language: &str) -> bool {
        match language {
            #[cfg(feature = "code-intel-js")]
            "javascript" | "typescript" | "tsx" => true,
            #[cfg(feature = "code-intel-stack")]
            "python" | "java" | "starlark" => true,
            #[cfg(feature = "code-intel-php")]
            "php" => true,
            #[cfg(feature = "code-intel-ruby")]
            "ruby" => true,
            _ => false,
        }
    }

    /// Start resolving a new importer. The JS resolver drops its file-system cache here so that
    /// every path it consults for this importer reaches the probe recorder again instead of being
    /// served from a cache entry an earlier importer filled; the path-arithmetic resolvers have no
    /// cache. Call once per importer, before its first [`resolve`](Self::resolve).
    pub(crate) fn begin_importer(&self) {
        match self {
            #[cfg(feature = "code-intel-js")]
            Self::Js(resolver) => resolver.begin_importer(),
            #[cfg(feature = "code-intel-stack")]
            Self::Python(_) | Self::Java(_) | Self::Starlark(_) => {}
            #[cfg(feature = "code-intel-php")]
            Self::Php(_) => {}
            #[cfg(feature = "code-intel-ruby")]
            Self::Ruby(_) => {}
        }
    }

    /// Resolve `import`'s module specifier, relative to `importer_rel` (a repo-relative forward-
    /// slashed path), to the repo-relative target file under `root`. Returns `None` on any miss —
    /// unresolvable specifier, target outside the repo, or a path the resolver declines to guess.
    /// Every path consulted, on a hit or a miss, is added to `probes`.
    ///
    /// The caller still validates the target is an indexed file and performs the name→export join;
    /// this method only answers "which file does this specifier point at".
    pub(crate) fn resolve(
        &self,
        root: &Path,
        importer_rel: &str,
        import: &ImportEdge,
        probes: &mut ProbeSet,
    ) -> Option<RelPath> {
        match self {
            #[cfg(feature = "code-intel-js")]
            Self::Js(resolver) => resolver.resolve(root, importer_rel, import, probes),
            #[cfg(feature = "code-intel-stack")]
            Self::Python(resolver) => resolver.resolve(root, importer_rel, import, probes),
            #[cfg(feature = "code-intel-stack")]
            Self::Java(resolver) => resolver.resolve(root, importer_rel, import, probes),
            #[cfg(feature = "code-intel-stack")]
            Self::Starlark(resolver) => resolver.resolve(importer_rel, import, probes),
            #[cfg(feature = "code-intel-php")]
            Self::Php(resolver) => resolver.resolve(root, importer_rel, import, probes),
            #[cfg(feature = "code-intel-ruby")]
            Self::Ruby(resolver) => resolver.resolve(root, importer_rel, import, probes),
        }
    }

    /// Resolve `import`'s imported name as a submodule of the module it names, for a name that binds
    /// no export there: a Python `from . import views` imports `views.py`. `package` is the file the
    /// module itself resolved to, if any. Only Python has submodules a `from` import can name; the
    /// other languages return `None`. Every path consulted is added to `probes`.
    #[cfg_attr(
        not(feature = "code-intel-stack"),
        allow(unused_variables, reason = "only the Python resolver reads them")
    )]
    pub(crate) fn resolve_submodule(
        &self,
        root: &Path,
        importer_rel: &str,
        package: Option<&RelPath>,
        import: &ImportEdge,
        probes: &mut ProbeSet,
    ) -> Option<RelPath> {
        match self {
            #[cfg(feature = "code-intel-js")]
            Self::Js(_) => None,
            #[cfg(feature = "code-intel-stack")]
            Self::Python(resolver) => resolver.resolve_submodule(root, importer_rel, package, import, probes),
            _ => None,
        }
    }

    /// The export name an import with no specific `imported` symbol binds to. JS/TS default imports
    /// (`import x from 'm'`) bind the target's `default` export, so `Js` returns `Some("default")`.
    /// A Python `import m` or Java `import a.b.C` with `imported == None` names no single export — a
    /// module (not one symbol) — so `Python`/`Java` return `None` and the join skips it. Without this
    /// distinction the join would fall back to `"default"` for every language and wrongly bind a bare
    /// Python `import m` to an unrelated `default = ...` / `def default` in the target.
    pub(crate) fn default_export_name(&self) -> Option<&'static str> {
        match self {
            #[cfg(feature = "code-intel-js")]
            Self::Js(_) => Some("default"),
            #[cfg(feature = "code-intel-stack")]
            Self::Python(_) | Self::Java(_) | Self::Starlark(_) => None,
            #[cfg(feature = "code-intel-php")]
            Self::Php(_) => None,
            #[cfg(feature = "code-intel-ruby")]
            Self::Ruby(_) => None,
        }
    }
}

/// Convert an absolute path under `root` to a repo-relative [`RelPath`] (forward-slashed to match
/// the scanner's key convention). Returns `None` for paths outside `root` or non-UTF-8 paths.
/// Shared by the resolver variants.
///
/// A Windows root can arrive in verbatim form (`\\?\D:\repo`, what `canonicalize` returns) while the
/// resolver hands back the plain form (`D:\repo\a.ts`), so the two are compared as normalised strings.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
fn to_repo_relative(root: &Path, target_abs: &Path) -> Option<RelPath> {
    let target = target_abs.to_str()?;
    if let Some(rel) = relative_to_root(root.to_str()?, target) {
        return Some(RelPath::from(rel.as_str()));
    }
    let canonical_root = std::fs::canonicalize(root).ok()?;
    relative_to_root(canonical_root.to_str()?, target).map(|rel| RelPath::from(rel.as_str()))
}

/// `target` relative to `root`, forward-slashed, ignoring a Windows verbatim prefix and the
/// separator style of either side. `None` when `target` is not strictly inside `root`.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack", test))]
fn relative_to_root(root: &str, target: &str) -> Option<String> {
    let root = normalize_separators(root);
    let target = normalize_separators(target);
    let rel = target.strip_prefix(root.trim_end_matches('/'))?.strip_prefix('/')?;
    (!rel.is_empty()).then(|| rel.to_owned())
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack", test))]
fn normalize_separators(path: &str) -> String {
    let plain = match path.strip_prefix(r"\\?\UNC\") {
        Some(unc) => format!(r"\\{unc}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_owned(),
    };
    plain.replace('\\', "/")
}

#[cfg(test)]
#[path = "resolver_relative_tests.rs"]
mod relative_to_root_tests;

/// Record `candidate` as consulted and return its repo-relative path when it is a regular file.
/// Used by the path-arithmetic resolvers, whose every probe is an `is_file` on a computed candidate.
#[cfg(feature = "code-intel-stack")]
fn probe_file(root: &Path, candidate: &Path, probes: &mut ProbeSet, fs: &FsProbeCache) -> Option<RelPath> {
    let rel = to_repo_relative(root, candidate)?;
    probes.insert_rel(&rel);
    let exists = fs.is_file(candidate);
    resolver_io::probe(candidate, exists, Coverage::Probed);
    exists.then_some(rel)
}

#[cfg(feature = "code-intel-js")]
pub(crate) mod js {
    //! JS/TS specifier resolution via `oxc_resolver` — the single source of truth for the oxc
    //! module-resolution config the crate uses.
    //!
    //! ## tsconfig path aliases
    //!
    //! A monorepo rarely imports by relative path. It writes `@app/hooks/useSettings`, and the
    //! mapping from that alias to a file lives in a `tsconfig.json` (`compilerOptions.baseUrl` +
    //! `paths`). With no tsconfig in play, oxc cannot resolve such a specifier, the cross-file stitch
    //! emits no edge, and `goto_definition` degrades to the local import binding — a same-file answer
    //! to a cross-file question.
    //!
    //! So the resolver runs with [`TsconfigDiscovery::Auto`] and resolves against the importing
    //! **file** (`resolve_file`, the only API `Auto` applies to). oxc then walks up from that file to
    //! the nearest `tsconfig.json` that actually *claims* it (via `files` / `include` / `exclude`, or
    //! a matching project reference) and applies its `baseUrl` / `paths` — the same config `tsc`
    //! would apply, including solution-style monorepo references. A file no tsconfig claims gets
    //! plain Node resolution rather than an unrelated ancestor's `compilerOptions`, matching
    //! `tsserver`.
    //!
    //! Resolution stays entirely oxc's: an alias resolves exactly when TypeScript would resolve it,
    //! and to the same file. A specifier still only resolves when the target exists on disk, so an
    //! alias pointing at nothing stays unresolved — a miss, never a guessed target.

    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock};

    use oxc_resolver::{
        FileMetadata, FileSystem, FileSystemOs, ResolveError, ResolveOptions, ResolverGeneric, TsconfigDiscovery,
    };
    use serde_json::Value;

    use super::js_workspace::{self, PNPM_WORKSPACE, ROOT_MANIFEST, Workspace};
    use super::{FsProbeCache, ProbeSet, to_repo_relative};
    use crate::intel::model::ImportEdge;
    use crate::intel::resolver_io::{self, Coverage};
    use crate::path::RelPath;

    /// Paths the file system was asked about, in call order. Shared between the resolver's
    /// [`RecordingFs`] and the [`JsResolver`] that drains it.
    #[derive(Clone, Default)]
    struct ProbeLog(Arc<Mutex<Vec<PathBuf>>>);

    impl ProbeLog {
        fn note(&self, path: &Path) {
            if let Ok(mut log) = self.0.lock() {
                log.push(path.to_path_buf());
            }
        }

        fn drain(&self) -> Vec<PathBuf> {
            self.0
                .lock()
                .map(|mut log| std::mem::take(&mut *log))
                .unwrap_or_default()
        }
    }

    /// oxc's real file system, with every consulted path recorded. oxc reaches the disk only through
    /// this trait (`metadata` for existence probes, `read*` for `package.json` / `tsconfig.json`),
    /// so the log is the complete input set of a resolution. A successful directory `metadata` is
    /// not logged: directories carry no state beyond the files in them, and those are logged.
    ///
    /// Every answer is memoised in the stitch's shared [`FsProbeCache`]. [`JsResolver::begin_importer`]
    /// empties oxc's own cache for every importer so its probes reach the log, which would otherwise
    /// make each importer stat its candidates and re-read every `package.json` and `tsconfig`
    /// `extends` chain from disk; the shared memo serves those answers again while the path is still
    /// logged on every call, so probes stay complete.
    struct RecordingFs {
        inner: FileSystemOs,
        log: ProbeLog,
        cache: Arc<FsProbeCache>,
    }

    impl RecordingFs {
        fn with_log(log: ProbeLog, cache: Arc<FsProbeCache>) -> Self {
            Self {
                inner: <FileSystemOs as FileSystem>::new(),
                log,
                cache,
            }
        }

        fn note_unless_dir(&self, path: &Path, result: &io::Result<FileMetadata>) {
            if !result.as_ref().is_ok_and(|meta| meta.is_dir()) {
                self.log.note(path);
            }
        }

        fn record_probe(path: &Path, result: &io::Result<FileMetadata>) {
            if !result.as_ref().is_ok_and(|meta| meta.is_dir()) {
                resolver_io::probe(path, result.as_ref().is_ok_and(|meta| meta.is_file()), Coverage::Probed);
            }
        }

        /// Record what a `symlink_metadata` probe of `path` found. oxc asks for this, not `metadata`,
        /// about nearly every candidate (it resolves a link through `canonicalize` afterwards), so it
        /// is where an absent candidate such as a shadowing `gen.ts` is seen. A directory or a link is
        /// not recorded here: a directory carries no state of its own, and a link is recorded by the
        /// `canonicalize` and `metadata` calls that follow it.
        fn record_link_probe(path: &Path, result: &io::Result<FileMetadata>) {
            match result {
                Ok(meta) if meta.is_dir() || meta.is_symlink() => {}
                Ok(meta) => resolver_io::probe(path, meta.is_file(), Coverage::Probed),
                Err(_) => resolver_io::probe(path, false, Coverage::Probed),
            }
        }

        /// The bytes at `path`, read from disk once per pass; the read is recorded on every call.
        fn read_memoised(&self, path: &Path) -> io::Result<Arc<[u8]>> {
            self.log.note(path);
            let read = self
                .cache
                .read(path, || FileSystem::read(&self.inner, path).map(Arc::from));
            resolver_io::note_read(path, read.as_ref().ok().map(|bytes| &bytes[..]), Coverage::Probed);
            read
        }
    }

    impl FileSystem for RecordingFs {
        fn new() -> Self {
            Self::with_log(ProbeLog::default(), Arc::default())
        }

        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.read_memoised(path).map(|bytes| bytes.to_vec())
        }

        fn read_to_string(&self, path: &Path) -> io::Result<String> {
            let bytes = self.read_memoised(path)?;
            String::from_utf8(bytes.to_vec())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"))
        }

        fn metadata(&self, path: &Path) -> io::Result<FileMetadata> {
            let result = self.cache.metadata(path, || FileSystem::metadata(&self.inner, path));
            self.note_unless_dir(path, &result);
            Self::record_probe(path, &result);
            result
        }

        fn symlink_metadata(&self, path: &Path) -> io::Result<FileMetadata> {
            let result = self
                .cache
                .symlink_metadata(path, || FileSystem::symlink_metadata(&self.inner, path));
            self.note_unless_dir(path, &result);
            Self::record_link_probe(path, &result);
            result
        }

        fn read_link(&self, path: &Path) -> Result<PathBuf, ResolveError> {
            self.log.note(path);
            let target = FileSystem::read_link(&self.inner, path);
            resolver_io::link(
                path,
                target.as_ref().ok().map(PathBuf::as_path),
                false,
                Coverage::Probed,
            );
            target
        }

        fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
            self.log.note(path);
            let canonical = self
                .cache
                .canonicalize(path, || FileSystem::canonicalize(&self.inner, path));
            resolver_io::link(
                path,
                canonical.as_ref().ok().map(PathBuf::as_path),
                true,
                Coverage::Probed,
            );
            canonical
        }
    }

    /// JS/TS module-resolution extensions, TS-first so a bare `./util` specifier binds to `util.ts`
    /// before `util.js` (matching `tsc`'s module-resolution precedence).
    pub(crate) const RESOLVE_EXTENSIONS: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];

    /// TS-aware Node resolver wrapping [`oxc_resolver`]. Built once per stitch and reused across all
    /// JS/TS importers — construction is expensive (it seeds oxc's file-system cache), and that cache
    /// is also what makes the per-file tsconfig discovery cheap, so never build one per file.
    pub struct JsResolver {
        inner: ResolverGeneric<RecordingFs>,
        log: ProbeLog,
        /// The canonical form of the repo root, computed on first use: oxc canonicalises some
        /// paths (a tsconfig's `extends` chain), and on a symlinked root those come back under it.
        canonical_root: OnceLock<Option<PathBuf>>,
        /// The workspace packages, taken from the shared probe cache on first use.
        workspace: OnceLock<Arc<Workspace>>,
        /// The probe cache shared with the stitch's other workers.
        cache: Arc<FsProbeCache>,
    }

    impl JsResolver {
        /// Construct the resolver. Configured for TS-aware Node resolution: TS extensions win, a
        /// `./util.js` specifier maps back to `util.ts` (TS's rewritten-extension convention), the
        /// standard import/require conditions are enabled for `package.json` `exports` maps, and
        /// tsconfig `baseUrl` / `paths` are discovered per importing file (see the module docs).
        pub(crate) fn new(cache: Arc<FsProbeCache>) -> Self {
            let ext_alias = |from: &str, to: &[&str]| (from.to_string(), to.iter().map(|s| (*s).to_string()).collect());
            let log = ProbeLog::default();
            let inner = ResolverGeneric::new_with_file_system(
                RecordingFs::with_log(log.clone(), Arc::clone(&cache)),
                ResolveOptions {
                    extensions: RESOLVE_EXTENSIONS.iter().map(|e| (*e).to_string()).collect(),
                    extension_alias: vec![
                        ext_alias(".js", &[".ts", ".tsx", ".js", ".jsx"]),
                        ext_alias(".mjs", &[".mts", ".mjs"]),
                        ext_alias(".cjs", &[".cts", ".cjs"]),
                    ],
                    condition_names: vec![
                        "node".to_string(),
                        "import".to_string(),
                        "require".to_string(),
                        "default".to_string(),
                    ],
                    symlinks: true,
                    tsconfig: Some(TsconfigDiscovery::Auto),
                    ..ResolveOptions::default()
                },
            );
            Self {
                inner,
                log,
                canonical_root: OnceLock::new(),
                workspace: OnceLock::new(),
                cache,
            }
        }

        /// Forget everything oxc has cached and everything recorded so far. oxc memoises every stat
        /// and parsed config, so without this a second importer would hit the cache for the paths
        /// the first one consulted and its probes would never reach the log. Config bytes stay
        /// memoised in the shared probe cache, so each config file is read from disk once per pass.
        ///
        /// Invariant: an importer's probes are exactly the paths its own resolution consulted, a
        /// function of that importer and the tree alone. The incremental re-stitch reaches an
        /// importer only through its own probes, so a probe borrowed from another importer (one
        /// that shared a cache with it) would outlive that importer's deletion or edit and leave rows
        /// a full scan does not write: oxc's tsconfig walk starts at the importer itself, so `a.ts`
        /// probes `a.ts/tsconfig.json`, a path no other importer depends on.
        pub(crate) fn begin_importer(&self) {
            self.inner.clear_cache();
            drop(self.log.drain());
        }

        /// Resolve `import`'s specifier for the importing file `importer_rel` to a repo-relative
        /// target under `root`. `None` on any oxc miss or out-of-repo path.
        ///
        /// Resolves against the **file** (not its directory): `TsconfigDiscovery::Auto` only applies
        /// to `resolve_file`, and it is what lets an aliased specifier find the tsconfig that governs
        /// this importer.
        pub(crate) fn resolve(
            &self,
            root: &Path,
            importer_rel: &str,
            import: &ImportEdge,
            probes: &mut ProbeSet,
        ) -> Option<RelPath> {
            if let Some(hit) = self.resolve_workspace(root, &import.specifier, probes) {
                return Some(hit);
            }
            let importer_abs = root.join(importer_rel);
            let resolved = self.inner.resolve_file(&importer_abs, &import.specifier);
            self.drain_into(root, probes);
            to_repo_relative(root, &resolved.ok()?.full_path())
        }

        /// Resolve a bare `specifier` that names a workspace package to the file in the package's
        /// own directory, so it resolves with no `node_modules` link. `None` when it names no
        /// workspace package or none of the package's entry candidates exists; the ordinary
        /// resolution then runs. The workspace declaration and the package's manifest are recorded
        /// as probes of a match, so editing either re-stitches the importer.
        fn resolve_workspace(&self, root: &Path, specifier: &str, probes: &mut ProbeSet) -> Option<RelPath> {
            if specifier.starts_with(['.', '/']) {
                return None;
            }
            let workspace = self.workspace.get_or_init(|| self.cache.workspace(root));
            let (dir, subpath) = workspace.locate(specifier)?;
            for config in [PNPM_WORKSPACE, ROOT_MANIFEST] {
                probes.insert_rel(&RelPath::from(config));
            }
            let package_dir = root.join(dir);
            let manifest_rel = format!("{dir}/{ROOT_MANIFEST}");
            probes.insert_rel(&RelPath::from(manifest_rel.as_str()));
            let manifest = self.cache.manifest(&package_dir.join(ROOT_MANIFEST));
            let manifest = manifest.as_deref().unwrap_or(&Value::Null);
            let hit = js_workspace::entry_candidates(manifest, subpath)
                .iter()
                .find_map(|candidate| self.inner.resolve(&package_dir, candidate).ok());
            self.drain_into(root, probes);
            to_repo_relative(root, &hit?.full_path())
        }

        /// Move the recorded paths that lie under the repo into `probes`. Paths above the root
        /// (the ancestors oxc walks looking for a `package.json`) are not repo state and are dropped.
        fn drain_into(&self, root: &Path, probes: &mut ProbeSet) {
            let canonical = self
                .canonical_root
                .get_or_init(|| std::fs::canonicalize(root).ok())
                .as_deref();
            for abs in self.log.drain() {
                let Some(abs) = abs.to_str() else { continue };
                let rel = root.to_str().and_then(|r| super::relative_to_root(r, abs)).or_else(|| {
                    canonical
                        .and_then(Path::to_str)
                        .and_then(|c| super::relative_to_root(c, abs))
                });
                if let Some(rel) = rel {
                    probes.insert_rel(&RelPath::from(rel.as_str()));
                }
            }
        }
    }
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[path = "resolver_fs_cache.rs"]
pub(crate) mod fs_cache;

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[path = "resolver_dir_listing.rs"]
mod dir_listing;

#[cfg(feature = "code-intel-js")]
#[path = "resolver_js_workspace.rs"]
mod js_workspace;

#[cfg(all(test, feature = "code-intel-js"))]
#[path = "resolver_js_workspace_tests.rs"]
mod js_workspace_tests;

#[cfg(feature = "code-intel-stack")]
#[path = "resolver_roots.rs"]
mod roots;

#[cfg(feature = "code-intel-stack")]
#[path = "resolver_python.rs"]
pub(crate) mod python;

#[cfg(feature = "code-intel-php")]
#[path = "resolver_php.rs"]
pub(crate) mod php;

#[cfg(feature = "code-intel-ruby")]
#[path = "resolver_ruby.rs"]
pub(crate) mod ruby;

/// Set the repo-relative roots Ruby constants are autoloaded from (`[code_intel] ruby_autoload_paths`).
/// Call before a stitch builds its resolvers.
#[cfg(feature = "code-intel-ruby")]
pub(crate) fn configure_ruby_autoload_paths(paths: &[String]) {
    ruby::configure(paths);
}

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "resolver_python_tests.rs"]
mod python_tests;

#[cfg(feature = "code-intel-python")]
#[path = "resolver_python_ty.rs"]
pub(crate) mod python_ty;

#[cfg(all(test, feature = "code-intel-python"))]
#[path = "resolver_python_ty_tests.rs"]
mod python_ty_tests;

/// The recorded table the component and the in-process resolver must both answer (ADR-0063).
#[cfg(all(test, feature = "code-intel-python"))]
#[path = "resolver_python_parity_tests.rs"]
mod resolver_python_parity_tests;

#[cfg(feature = "code-intel-stack")]
pub(crate) mod java {
    //! Java fully-qualified-name resolution over conventional Maven/Gradle source roots.
    //!
    //! A Java import `com.example.Foo` names a public type `Foo` in package `com.example`, which by
    //! convention lives at `<source-root>/com/example/Foo.java`. The source roots are the standard
    //! layout (`src/main/java`, `src/test/java`, `src`, and the directory itself) under every
    //! directory holding a `pom.xml`, `build.gradle` or `build.gradle.kts` and holding the import's
    //! top-level package directory, the nearest to the importer first, then the same layout at the
    //! repository root. The first `.java` file that exists on disk is the target. A nested-type
    //! import (`com.example.Outer.Inner`) falls back to shorter prefixes, so it resolves to the file
    //! of its enclosing top-level type (`com/example/Outer.java`). Wildcard imports
    //! (`com.example.*`) resolve to `None` (no single target).
    //!
    //! The project directories are found once per resolver, by walking the repository. A project
    //! added after that walk is seen by the next stitch, not by the importers of the current one.
    //!
    //! A static import (`import static a.b.C.method;`) names a member of `C`, so the same fallback
    //! resolves it to `a/b/C.java`; `import static a.b.C.*;` names the class and resolves to it too.
    //! A package wildcard (`import a.b.*;`) and a reference to a class of the importer's own package
    //! name no single file and are not edges.

    use std::path::Path;
    use std::sync::{Arc, OnceLock};

    use ahash::AHashSet;

    use super::roots::{self, SourceRoot};
    use super::{FsProbeCache, ProbeSet, probe_file};
    use crate::intel::model::ImportEdge;
    use crate::intel::resolver_io;
    use crate::path::RelPath;

    /// Source roots of one project and of the repository root, most-specific first. Covers the
    /// Maven/Gradle standard directory layout plus a bare `src/` and the project directory itself
    /// (flat / single-module).
    const SOURCE_ROOTS: &[&str] = &["src/main/java", "src/test/java", "src", ""];

    /// Files that mark a directory as a Maven or Gradle project.
    const MANIFESTS: &[&str] = &["pom.xml", "build.gradle", "build.gradle.kts"];

    /// Resolves Java imports. Discovers the repository's source roots on first use.
    #[derive(Default)]
    pub struct JavaResolver {
        roots: OnceLock<Vec<SourceRoot>>,
        fs: Arc<FsProbeCache>,
    }

    impl JavaResolver {
        /// This resolver, probing files through `fs`, a cache shared with other resolvers.
        pub(crate) fn with_fs(self, fs: Arc<FsProbeCache>) -> Self {
            Self { fs, ..self }
        }

        /// Resolve `import`'s fully-qualified name (`com.example.Foo`) to `<root>/com/example/Foo.java`
        /// under some source root. `None` for wildcard imports or when no matching file exists.
        pub(crate) fn resolve(
            &self,
            root: &Path,
            importer_rel: &str,
            import: &ImportEdge,
            probes: &mut ProbeSet,
        ) -> Option<RelPath> {
            let fqn = import.specifier.as_str();
            let parts: Vec<&str> = fqn.split('.').collect();
            if parts.len() < 2 || parts.iter().any(|p| p.is_empty() || *p == "*") {
                return None;
            }
            let source_roots = self.source_roots(root, importer_rel, parts[0]);
            // The full name first, then shorter prefixes: `com.acme.Outer.Inner` names a nested
            // type declared in `com/acme/Outer.java`.
            for len in (2..=parts.len()).rev() {
                let rel_java = format!("{}.java", parts[..len].join("/"));
                for source_root in &source_roots {
                    let mut base = root.to_path_buf();
                    base.extend(source_root.split('/').filter(|segment| !segment.is_empty()));
                    if let Some(hit) = probe_file(root, &base.join(&rel_java), probes, &self.fs) {
                        return Some(hit);
                    }
                }
            }
            None
        }

        /// The source roots to search for a type whose top-level package is `first`: the project
        /// roots that hold that package, nearest to the importer first, then [`SOURCE_ROOTS`].
        fn source_roots(&self, root: &Path, importer_rel: &str, first: &str) -> Vec<String> {
            let project_roots = self
                .roots
                .get_or_init(|| roots::discover(root, MANIFESTS, SOURCE_ROOTS, SOURCE_ROOTS, package_dirs));
            roots::nearest(project_roots, importer_rel, first)
                .chain(SOURCE_ROOTS.iter().copied())
                .map(str::to_string)
                .collect()
        }
    }

    /// The names of the subdirectories of `dir`: the top-level packages it holds.
    fn package_dirs(dir: &Path) -> AHashSet<String> {
        let Ok(entries) = resolver_io::read_dir(dir) else {
            return AHashSet::new();
        };
        entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect()
    }
}

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "resolver_stack_tests.rs"]
mod stack_tests;

#[cfg(all(test, feature = "code-intel-js"))]
mod js_tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn import(specifier: &str) -> ImportEdge {
        ImportEdge {
            local: "x".to_string(),
            specifier: specifier.to_string(),
            imported: Some("x".to_string()),
            is_type: false,
            local_start: 0,
            module_only: false,
        }
    }

    fn write(dir: &Path, rel: &str, body: &str) {
        let abs = dir.join(rel);
        fs::create_dir_all(abs.parent().unwrap()).unwrap();
        fs::write(abs, body).unwrap();
    }

    fn resolve(
        resolver: &SpecifierResolver,
        root: &Path,
        importer: &str,
        specifier: &str,
    ) -> (Option<RelPath>, ProbeSet) {
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(root, importer, &import(specifier), &mut probes);
        (hit, probes)
    }

    /// A TS-first resolver that found `util.js` must still depend on the `util.ts` it tried first:
    /// adding that file shadows the hit.
    #[test]
    fn hit_and_the_higher_precedence_misses_are_recorded() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "util.js", "export const x = 1;\n");
        write(tmp.path(), "app.ts", "");
        let resolver = SpecifierResolver::for_language("typescript").unwrap();
        resolver.begin_importer();
        let (hit, probes) = resolve(&resolver, tmp.path(), "app.ts", "./util");
        assert_eq!(
            hit.and_then(|r| r.as_str().map(str::to_string)),
            Some("util.js".to_string())
        );
        assert!(probes.contains("util.ts"), "the shadowing candidate must be recorded");
        assert!(probes.contains("util.js"), "the hit must be recorded");
    }

    /// A tsconfig is state the result depends on: its path must be recorded so an edit re-stitches.
    #[test]
    fn the_tsconfig_that_governed_the_resolution_is_recorded() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#,
        );
        write(tmp.path(), "lib/thing.ts", "export const x = 1;\n");
        write(tmp.path(), "src/app.ts", "");
        let resolver = SpecifierResolver::for_language("typescript").unwrap();
        resolver.begin_importer();
        let (hit, probes) = resolve(&resolver, tmp.path(), "src/app.ts", "@lib/thing");
        assert_eq!(
            hit.and_then(|r| r.as_str().map(str::to_string)),
            Some("lib/thing.ts".to_string())
        );
        assert!(probes.contains("tsconfig.json"));
        assert!(probes.contains("lib/thing.ts"));
    }

    /// A candidate oxc found absent (`util.ts`, tried before the `util.js` it resolved to) is part of
    /// the resolver's recorded inputs, so a rescan that finds it present sees an input changed even
    /// though the file is not indexed.
    #[test]
    fn an_absent_candidate_is_recorded_as_a_resolver_input() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "util.js", "export const x = 1;\n");
        write(tmp.path(), "app.ts", "");
        let recording = resolver_io::Recording::begin(tmp.path(), |rel| rel.ends_with(".js") || rel == "app.ts");
        let resolver = SpecifierResolver::for_language("typescript").unwrap();
        resolver.begin_importer();
        let (hit, _) = resolve(&resolver, tmp.path(), "app.ts", "./util");
        let recorded = recording.finish();
        assert!(hit.is_some());
        let seen = recorded.file("util.ts").expect("the absent candidate is recorded");
        assert_eq!(seen.seen, resolver_io::Seen::Absent);
        assert!(seen.probed);
        write(tmp.path(), "util.ts", "");
        assert!(recorded.differs(tmp.path()), "the candidate appearing must differ");
    }

    /// A config file is read from disk once per resolver: a later importer is served the bytes read
    /// for the first, yet still lists the file among its probes.
    #[test]
    fn a_config_is_read_once_but_recorded_for_every_importer() {
        let tmp = TempDir::new().unwrap();
        let alias = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#;
        write(tmp.path(), "tsconfig.json", alias);
        write(tmp.path(), "lib/thing.ts", "export const x = 1;\n");
        write(tmp.path(), "src/a.ts", "");
        write(tmp.path(), "src/b.ts", "");
        let resolver = SpecifierResolver::for_language("typescript").unwrap();

        resolver.begin_importer();
        let (first, _) = resolve(&resolver, tmp.path(), "src/a.ts", "@lib/thing");
        assert!(first.is_some());

        write(tmp.path(), "tsconfig.json", "{}");
        resolver.begin_importer();
        let (second, probes) = resolve(&resolver, tmp.path(), "src/b.ts", "@lib/thing");
        assert_eq!(
            second.and_then(|r| r.as_str().map(str::to_string)),
            Some("lib/thing.ts".to_string()),
            "the second importer must be served the tsconfig the first one read"
        );
        assert!(probes.contains("tsconfig.json"));
    }

    /// oxc memoises every stat. Without `begin_importer` a second importer's probes would silently
    /// shrink to what the first one left uncached; with it they are complete again.
    #[test]
    fn begin_importer_makes_a_second_importers_probes_complete() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "util.ts", "export const x = 1;\n");
        write(tmp.path(), "a.ts", "");
        write(tmp.path(), "b.ts", "");
        let resolver = SpecifierResolver::for_language("typescript").unwrap();

        resolver.begin_importer();
        let (_, first) = resolve(&resolver, tmp.path(), "a.ts", "./util");
        let (_, cached) = resolve(&resolver, tmp.path(), "b.ts", "./util");
        assert!(first.contains("util.ts"));
        assert!(
            !cached.contains("util.ts"),
            "the cache must hide the probe, or this test proves nothing"
        );

        resolver.begin_importer();
        let (_, second) = resolve(&resolver, tmp.path(), "b.ts", "./util");
        assert!(second.contains("util.ts"));
    }

    /// An importer's probes are its own: resolving `a.ts` first in the same directory must not
    /// charge `b.ts` with `a.ts`'s probes (a resolver that walks for a tsconfig from the importer
    /// itself probes `a.ts/tsconfig.json`). Deleting `a.ts` re-stitches only the importers that probed it, so a
    /// borrowed probe would survive in `b.ts`'s rows where a full scan writes none.
    #[test]
    fn an_importers_probes_do_not_depend_on_the_importers_before_it() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "util.ts", "export const x = 1;\n");
        write(tmp.path(), "a.ts", "");
        write(tmp.path(), "b.ts", "");

        let shared = SpecifierResolver::for_language("typescript").unwrap();
        shared.begin_importer();
        let _ = resolve(&shared, tmp.path(), "a.ts", "./util");
        shared.begin_importer();
        let (_, after_a) = resolve(&shared, tmp.path(), "b.ts", "./util");

        let fresh = SpecifierResolver::for_language("typescript").unwrap();
        fresh.begin_importer();
        let (_, alone) = resolve(&fresh, tmp.path(), "b.ts", "./util");

        assert!(!after_a.contains("a.ts/tsconfig.json"));
        assert_eq!(after_a.hashes(), alone.hashes());
    }

    /// A specifier that resolves to nothing is the case probes exist for: the candidates it failed
    /// on are the only way a later-added file can find this importer.
    #[test]
    fn an_unresolved_specifier_still_records_what_it_tried() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "app.ts", "");
        let resolver = SpecifierResolver::for_language("typescript").unwrap();
        resolver.begin_importer();
        let (hit, probes) = resolve(&resolver, tmp.path(), "app.ts", "./missing");
        assert_eq!(hit, None);
        assert!(probes.contains("missing.ts"));
        assert!(
            probes.contains("missing"),
            "a directory candidate must be recorded for later creation"
        );
    }
}
