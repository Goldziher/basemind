//! Path-filtering for the scanner: include/exclude globs + submodule pruning (`Filters`), and the
//! incremental-path indexability oracle with full nested-`.gitignore` stacking (`IndexFilter`).
//!
//! Split out of `scanner.rs` to keep that module under the 1000-line cap; the filtering concern is
//! self-contained and shared between the full scan, the incremental `scan_paths`, and the watcher.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ahash::{AHashMap, AHashSet};
use ignore::WalkBuilder;

use crate::config::Config;
use crate::config::list_only::{ListKind, ListOnly, kind_of};
use crate::config::rules::expand_pattern;
use crate::lang_rules::{Detection, LangRules};
use crate::scanner::{ScanError, ScanSource, submodule_roots_for_source};
use crate::scanner_gate::Gate;

/// Exclude globs that are **always** applied, on top of (never replaced by) the user's
/// `scan.exclude`. These are near-universal build-artifact, dependency-cache, VCS, and editor
/// directories that are never worth indexing: indexing them wastes scan time, pollutes symbol /
/// reference results with vendored or generated code. A `bazel-*` directory is not listed: authored source
/// may carry that name, so `DirPruner::keep` drops only a `bazel-*` symlink (Bazel's convenience links).
/// Keeping this a hard floor (rather than leaning on the user-replaceable `default_exclude`) means a
/// user who narrows `scan.exclude` to a single custom pattern still gets these pruned.
const FLOOR_EXCLUDES: &[&str] = &[
    "**/node_modules/**",
    "**/dist/**",
    "**/build/**",
    "**/out/**",
    "**/coverage/**",
    "**/.next/**",
    "**/.nuxt/**",
    "**/.svelte-kit/**",
    "**/.venv/**",
    "**/venv/**",
    "**/__pycache__/**",
    "**/*.pyc",
    "**/.pytest_cache/**",
    "**/.mypy_cache/**",
    "**/.ruff_cache/**",
    "**/.tox/**",
    "**/target/**",
    "**/.gradle/**",
    "**/vendor/**",
    "**/.terraform/**",
    "**/bazel-out/**",
    "**/bazel-bin/**",
    "**/bazel-testlogs/**",
    "**/.git/**",
    "**/.basemind/**",
    "**/.idea/**",
    "**/.DS_Store",
    // Tool and package-manager caches: regenerated on demand and never authored. Judgment calls:
    // `.yarn/cache` holds the zip archives of Yarn's zero-install layout, committed by some
    // repositories but binary and unreadable either way; `.hypothesis` may carry committed
    // example databases, which are opaque data, not source; `.cache` is the generic XDG-style
    // cache directory. `floor_allow` re-includes any of them.
    "**/.cache/**",
    "**/.terragrunt-cache/**",
    "**/.turbo/**",
    "**/.parcel-cache/**",
    "**/.nox/**",
    "**/.hypothesis/**",
    "**/.pnpm-store/**",
    "**/.yarn/cache/**",
    "**/.angular/**",
    "**/.sass-cache/**",
    "**/.ccache/**",
    "**/.dart_tool/**",
    "**/__pypackages__/**",
    "**/.eggs/**",
    "**/*.egg-info/**",
    "**/.ipynb_checkpoints/**",
    "**/.cargo/registry/**",
    "**/.docusaurus/**",
    "**/.vite/**",
    "**/.cache-loader/**",
    "**/.eslintcache",
    "**/.coverage",
    // Credentials and key material: indexing them makes the secret searchable by every agent that
    // can query the index. `[scan] floor_allow` lists the entry (`.env.*`, `*.pem`) to opt back in,
    // but a repository's own file may only do so with the operator grant
    // [`ALLOW_REPO_CREDENTIALS_ENV`] — see [`FLOOR_CREDENTIALS`].
    "**/.env",
    "**/.env.*",
    "**/.aws/**",
    "**/.ssh/**",
    "**/.gnupg/**",
    "**/.npmrc",
    "**/.pypirc",
    "**/.netrc",
    "**/.git-credentials",
    "**/id_rsa",
    "**/id_dsa",
    "**/id_ecdsa",
    "**/id_ed25519",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/*.jks",
    "**/*.keystore",
];

/// Lockfiles: machine-written dependency pins that are never source. Parsing them floods the code
/// map with meaningless symbols (a `.terraform.lock.hcl` is valid HCL) and fills the document store
/// with chunks no one searches for. Part of the always-on floor (see [`floor_entries`]) as list-only
/// rules (see [`lockfile_list_rules`]): recorded as present, never opened. `[scan] floor_allow`
/// re-includes one by name (`go.sum`, `*.lock`). Every entry is a file name
/// or a suffix on one; `go.mod`, `Makefile.lock.py` and `lockdown.py` do not match.
pub(crate) const LOCKFILE_GLOBS: &[&str] = &[
    "**/.terraform.lock.hcl",
    "**/*.lock",
    "**/*.lockb",
    "**/*.lockfile",
    "**/*.lock.json",
    "**/*.lock.hcl",
    "**/*.lock.yaml",
    "**/package-lock.json",
    "**/npm-shrinkwrap.json",
    "**/pnpm-lock.yaml",
    "**/yarn.lock",
    "**/bun.lock",
    "**/go.sum",
    "**/Cargo.lock",
    "**/poetry.lock",
    "**/uv.lock",
    "**/Pipfile.lock",
    "**/composer.lock",
    "**/Gemfile.lock",
    "**/Chart.lock",
    "**/gradle.lockfile",
    "**/flake.lock",
    "**/pdm.lock",
    "**/mix.lock",
    "**/pubspec.lock",
    "**/Podfile.lock",
    "**/packages.lock.json",
    "**/deno.lock",
];

/// Every always-on floor entry: [`FLOOR_EXCLUDES`] then [`LOCKFILE_GLOBS`].
pub(crate) fn floor_entries() -> impl Iterator<Item = &'static str> {
    FLOOR_EXCLUDES.iter().chain(LOCKFILE_GLOBS).copied()
}

/// The credential/key subset of [`FLOOR_EXCLUDES`]: a repository's own `[scan] floor_allow` may not
/// remove one of these without the operator grant [`ALLOW_REPO_CREDENTIALS_ENV`]. Kept as an
/// explicit subset (asserted in tests) so the gate names exactly the secret material rather than
/// the whole floor — re-including a build artifact (`build`, `vendor`) needs no grant.
const FLOOR_CREDENTIALS: &[&str] = &[
    "**/.env",
    "**/.env.*",
    "**/.aws/**",
    "**/.ssh/**",
    "**/.gnupg/**",
    "**/.npmrc",
    "**/.pypirc",
    "**/.netrc",
    "**/.git-credentials",
    "**/id_rsa",
    "**/id_dsa",
    "**/id_ecdsa",
    "**/id_ed25519",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/*.jks",
    "**/*.keystore",
];

/// Operator opt-in to let a repository's `[scan] floor_allow` remove a credential-floor entry
/// (`.env`, `*.pem`, SSH keys, ...). Without it the entry is ignored, so a cloned repo cannot
/// un-exclude the operator's untracked secrets and have them indexed.
pub const ALLOW_REPO_CREDENTIALS_ENV: &str = "BASEMIND_ALLOW_REPO_CREDENTIALS";

/// Whether the operator granted removal of credential-floor entries: the engine configuration's
/// trust policy, never the repository's `basemind.toml`.
fn repo_credentials_granted() -> bool {
    crate::config::engine::with(|config| config.trust.allow_repo_credentials)
}

/// Floor entries that `[scan] floor_allow` may never remove: indexing VCS internals or basemind's
/// own state would corrupt the index.
const FLOOR_PROTECTED: &[&str] = &["**/.git/**", "**/.basemind/**"];

/// Directory names the always-on floor drops (`build`, `vendor`, `bazel-out`, ...): the `**/name/**`
/// entries, minus the protected ones. `basemind init` uses them to tell a tracked directory the floor
/// would hide from one that is simply source.
pub fn floor_dir_names() -> impl Iterator<Item = &'static str> {
    FLOOR_EXCLUDES
        .iter()
        .copied()
        .filter(|p| !FLOOR_PROTECTED.contains(p) && p.starts_with("**/") && p.ends_with("/**"))
        .map(floor_name)
}

/// The directory / file name a floor pattern targets: `**/build/**` -> `build`, `**/*.pyc` -> `*.pyc`.
fn floor_name(pattern: &str) -> &str {
    let p = pattern.strip_prefix("**/").unwrap_or(pattern);
    p.strip_suffix("/**").unwrap_or(p)
}

/// True when a `floor_allow` entry names `pattern`: the pattern itself, its directory name, or the
/// `**/name/**` form, ignoring surrounding slashes.
fn floor_allow_names(entry: &str, pattern: &str) -> bool {
    let e = entry.trim().trim_matches('/');
    e == pattern || e == floor_name(pattern) || format!("**/{e}/**") == pattern
}

/// The always-on exclude floor minus the entries removed via `[scan] floor_allow`. A credential
/// entry may only be removed when the operator granted it (`credentials_granted`); otherwise the
/// entry is ignored with a warning and the secret stays excluded.
fn effective_floor(floor_allow: &[String], credentials_granted: bool) -> Vec<&'static str> {
    for entry in floor_allow {
        let matched = floor_entries().any(|p| floor_allow_names(entry, p));
        let protected = FLOOR_PROTECTED.iter().any(|p| floor_allow_names(entry, p));
        let credential = FLOOR_CREDENTIALS.iter().any(|p| floor_allow_names(entry, p));
        if protected {
            tracing::warn!(entry, "[scan] floor_allow cannot remove this entry; it stays excluded");
        } else if credential && !credentials_granted {
            tracing::warn!(
                entry,
                env = ALLOW_REPO_CREDENTIALS_ENV,
                "refusing [scan] floor_allow on credential material from basemind.toml: it stays \
                 excluded; set the grant to re-include secrets deliberately"
            );
        } else if !matched {
            tracing::warn!(
                entry,
                "[scan] floor_allow entry matches no exclude-floor entry; ignored"
            );
        }
    }
    floor_entries()
        .filter(|p| {
            FLOOR_PROTECTED.contains(p)
                || !floor_allow
                    .iter()
                    .any(|e| floor_allow_names(e, p) && (!FLOOR_CREDENTIALS.contains(p) || credentials_granted))
        })
        .collect()
}

/// Globs (`**/<name>`) that re-include the lockfiles `[scan] floor_allow` names exactly. Removing
/// `**/yarn.lock` from the floor is not enough while the broader `**/*.lock` still matches the
/// file, so a named lockfile also gets a `!` entry in [`lockfile_list_rules`]. A wildcard entry
/// (`*.lock`) removes its own floor pattern and re-includes nothing else.
fn lockfile_reallow(floor_allow: &[String]) -> Vec<String> {
    floor_allow
        .iter()
        .map(|e| e.trim().trim_matches('/'))
        .filter(|e| !e.contains(['*', '?', '[', '{']))
        .filter(|e| LOCKFILE_GLOBS.iter().any(|p| floor_name(p) == *e))
        .map(|e| format!("!**/{e}"))
        .collect()
}

/// The ordered list-only rules the floor contributes: its lockfile patterns that `floor_allow` left
/// in place, then the user's `[scan] list_only`, then the `!` entries re-including the lockfiles `floor_allow`
/// names, so `floor_allow` wins over a default list entry. An empty user list lists nothing, the
/// floor's lockfile patterns included. Lockfiles are
/// listed, never read and never dropped outright, so an agent still sees where they are.
fn lockfile_list_rules(floor: &[&str], floor_allow: &[String], user: &[String]) -> Vec<String> {
    if user.is_empty() {
        return Vec::new();
    }
    floor
        .iter()
        .copied()
        .filter(|p| LOCKFILE_GLOBS.contains(p))
        .map(str::to_string)
        .chain(user.iter().cloned())
        .chain(lockfile_reallow(floor_allow))
        .collect()
}

pub struct Filters {
    /// The document and vector stack this scan hands chunks and documents to, bound once here so
    /// no file pays for resolving it.
    #[cfg(any(feature = "documents", feature = "code-search"))]
    pub(crate) retrieval: crate::scan_retrieval::Retrieval,
    include: globset::GlobSet,
    exclude: globset::GlobSet,
    /// `[scan] list_only`: files recorded as present and never opened. See [`Filters::listed_kind`].
    list_only: ListOnly,
    /// Directory-level view of `exclude`: every `P/**` pattern also present as bare `P`, so a
    /// directory can be pruned before its children are ever stat'd. See [`dir_exclude_patterns`].
    dir_exclude: Arc<globset::GlobSet>,
    /// Mirror of `config.scan.max_file_bytes`; the per-file size cap is enforced by the scanner.
    pub(crate) max_file_bytes: u64,
    /// Mirror of `config.documents.max_file_bytes`, the cap for the document tier.
    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    pub(crate) doc_max_file_bytes: u64,
    /// [`crate::config::rules::code_digest`] / [`crate::config::rules::doc_digest`] of the config
    /// this scan runs under; cached derived data is reusable only under the same digest.
    #[cfg_attr(not(feature = "code-search"), allow(dead_code))]
    pub(crate) code_digest: String,
    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    pub(crate) doc_digest: String,
    /// [`crate::config::rules::doc_guard_digest`]: the limits a document's timeout tombstone is
    /// bound to.
    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    pub(crate) doc_guard_digest: String,
    /// The current scan's document-phase budget (`[documents] phase_budget_secs`), re-armed by every
    /// drive. Shared with extraction through [`crate::extract::doc_record::DocConfig::phase`].
    pub(crate) doc_phase: std::sync::Arc<crate::backpressure::DocPhase>,
    /// Whether the document embedder works, probed on the first document that owes vectors.
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    doc_embedder_ready: std::sync::OnceLock<bool>,
    /// The model identity code vectors are stamped with and reused under: the
    /// `[documents] embedding_preset`'s [`crate::embeddings::model_key`].
    #[cfg(feature = "code-search")]
    pub(crate) model_key: String,
    /// [`crate::config::DocumentsConfig::effective_phase_budget_secs`], to re-arm [`Self::doc_phase`].
    pub(crate) doc_phase_budget_secs: u64,
    /// The engine whose pools and memory probe this scan runs under, bound once here so every
    /// worker re-enters the same scope (ADR-0050 decision 7).
    pub(crate) pools: std::sync::Arc<crate::engine::pools::EnginePools>,
    /// The engine's events sink this pass's admission gates report to; the process default until the
    /// scan entry point hands over the engine's own.
    pub(crate) events: crate::events::Sink,
    /// Pre-built `"{root}/"` prefix strings for each skipped submodule root — avoids a `format!`
    /// allocation per candidate file in the `allows` hot path. Empty when there are no submodules
    /// or `config.scan.skip_submodules` is off. `Arc` so [`Filters::dir_pruner`] is a refcount bump.
    submodule_prefixes: Arc<[String]>,
    /// Mirror of `config.scan.eager_l2`. When true the scanner runs L2 extraction inline
    /// with L1 and pushes calls to the Fjall index. Off → calls index stays stale until
    /// the on-demand lazy path runs.
    pub(crate) eager_l2: bool,
    /// Compiled `[languages]` overrides; see [`Filters::detect_lang`].
    lang: LangRules,
    /// `[documents] include/exclude`: which non-code files are indexed as documents.
    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    doc_scope: Gate,
    /// `[documents] embed_include/embed_exclude`.
    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    doc_embed: Gate,
    /// `[code_search] embed_include/embed_exclude`.
    #[cfg_attr(not(feature = "code-search"), allow(dead_code))]
    code_embed: Gate,
    /// Canonical `"{extra_root}/"` prefixes of `scan.extra_roots`, used to turn an extra-root
    /// file's absolute key back into the root-relative path the globs are written against.
    extra_prefixes: Vec<String>,
    /// Set by the full scan when the embed policy (see `config::rules::embed_policy_digest`) changed
    /// since the last scan: unchanged files must then be re-flushed so their vector rows are rebuilt.
    #[cfg_attr(not(any(feature = "code-search", feature = "documents")), allow(dead_code))]
    pub(crate) reflush_embeds: bool,
    /// Validate each blob the pass would otherwise trust for existing: a scan of this workspace
    /// never finished (see [`crate::scan_evidence::blobs_need_verifying`]), or the caller named
    /// these paths to have them looked at again.
    pub(crate) verify_blobs: bool,
    /// Set by the full pass that verifies blobs after an unclean stop: the vector rows written
    /// shortly before it may be lost too, so every indexed path is owed its rows again.
    #[cfg_attr(not(any(feature = "code-search", feature = "documents")), allow(dead_code))]
    pub(crate) vector_rows_unsure: bool,
    /// Set by the first code-chunk embedding that fails in this pass (a model that cannot load or
    /// download): the rest of the pass indexes the keyword lane only instead of retrying per file.
    #[cfg(feature = "code-search")]
    pub(crate) code_embed_failed: std::sync::atomic::AtomicBool,
    /// Documents this pass has given their vectors, bumped by the extraction workers. The pass's
    /// embedding progress ([`crate::embed_progress`]) reads it once per drive chunk.
    #[cfg(feature = "documents")]
    pub(crate) docs_embedded: std::sync::atomic::AtomicUsize,
    /// The dependency documentation a full working-tree pass indexes under `deps/...` (ADR-0049),
    /// resolved once by its candidate walk; unset on every other pass.
    dep_docs: std::sync::OnceLock<crate::deps_docs::DepDocs>,
    /// The checkout's staging index, read by a working-tree pass: what vouches for a file without a read.
    pub(crate) checkout: Option<crate::scanner_checkout::CheckoutIndex>,
    /// A sibling worktree's file map, when `[scan] seed_worktree_map` found one for this tree: the
    /// evidence [`crate::scanner_seed`] indexes a file from without reading it.
    pub(crate) seed: Option<ahash::AHashMap<crate::path::RelPath, crate::store::FileEntry>>,
    /// ADR-0061: this pass's workspace byte cap; `None` off (the default), so no file pays for it.
    pub(crate) cap: Option<Arc<crate::scanner_cap::ScanCap>>,
}

impl Filters {
    pub(crate) fn build(
        config: &Config,
        submodule_roots: Vec<String>,
        retrieval: crate::scan_retrieval::Retrieval,
    ) -> Result<Self, ScanError> {
        let include_patterns: Vec<String> = config.scan.include.iter().flat_map(|p| expand_pattern(p)).collect();
        let include = compile_globs(include_patterns.iter().map(String::as_str))?;
        let floor = effective_floor(&config.scan.floor_allow, repo_credentials_granted());
        let user_excludes: Vec<String> = config.scan.exclude.iter().flat_map(|p| expand_pattern(p)).collect();
        let exclude_patterns: Vec<String> = floor
            .iter()
            .copied()
            .filter(|p| !LOCKFILE_GLOBS.contains(p))
            .map(str::to_string)
            .chain(user_excludes.iter().cloned())
            .collect();
        let exclude = compile_globs(exclude_patterns.iter().map(String::as_str))?;
        let list_only_rules: Vec<String> =
            lockfile_list_rules(&floor, &config.scan.floor_allow, &config.scan.list_only);
        let dir_exclude = compile_globs(dir_exclude_patterns(&exclude_patterns).iter().map(String::as_str))?;
        let submodule_prefixes: Arc<[String]> = if config.scan.skip_submodules {
            submodule_roots
                .into_iter()
                .map(|s| s.trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .map(|r| format!("{r}/"))
                .collect()
        } else {
            Arc::from([] as [String; 0])
        };
        let extra_prefixes = config
            .scan
            .extra_roots
            .iter()
            .filter_map(|r| r.canonicalize().ok())
            .filter_map(|r| {
                r.to_str()
                    .map(|s| format!("{}/", s.replace('\\', "/").trim_end_matches('/')))
            })
            .collect();
        #[cfg(not(any(feature = "documents", feature = "code-search")))]
        let _ = retrieval;
        #[cfg(feature = "documents")]
        retrieval.documents.warn_unavailable_settings(&config.documents);
        #[cfg(feature = "code-search")]
        let model_key = retrieval
            .embedder
            .model_id(&crate::scan_retrieval::EmbedderSpec::from_config(config));
        let doc_digest = crate::config::rules::doc_digest(&config.documents, &config.resources);
        #[cfg(feature = "documents")]
        #[cfg(feature = "intelligence")]
        let doc_digest = crate::extract::doc_tessdata::mark_digest(doc_digest);
        let doc_guard_digest = crate::config::rules::doc_guard_digest(&config.documents, &doc_digest);
        Ok(Self {
            #[cfg(any(feature = "documents", feature = "code-search"))]
            retrieval,
            include,
            exclude,
            list_only: ListOnly::new(&list_only_rules).map_err(ScanError::BadGlob)?,
            dir_exclude: Arc::new(dir_exclude),
            max_file_bytes: config.scan.max_file_bytes,
            doc_max_file_bytes: config.documents.max_file_bytes,
            code_digest: crate::config::rules::code_digest(&config.code_search),
            doc_digest,
            doc_guard_digest,
            doc_phase: std::sync::Arc::default(),
            #[cfg(all(feature = "documents", feature = "intelligence"))]
            doc_embedder_ready: std::sync::OnceLock::new(),
            #[cfg(feature = "code-search")]
            model_key,
            doc_phase_budget_secs: config.documents.effective_phase_budget_secs(),
            pools: crate::engine::pools::current().unwrap_or_default(),
            events: crate::events::Sink::process_default(),
            submodule_prefixes,
            eager_l2: config.scan.eager_l2,
            lang: LangRules::from_config(&config.languages).map_err(ScanError::BadLanguage)?,
            doc_scope: Gate::build(&config.documents.include, &config.documents.exclude)?,
            doc_embed: Gate::build(&config.documents.embed_include, &config.documents.embed_exclude)?,
            code_embed: Gate::build(&config.code_search.embed_include, &config.code_search.embed_exclude)?,
            extra_prefixes,
            reflush_embeds: false,
            verify_blobs: false,
            vector_rows_unsure: false,
            #[cfg(feature = "code-search")]
            code_embed_failed: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "documents")]
            docs_embedded: std::sync::atomic::AtomicUsize::new(0),
            dep_docs: std::sync::OnceLock::new(),
            checkout: None,
            seed: None,
            cap: None,
        })
    }

    /// This pass's admission gate for `setting`, reporting waits to the engine's sink.
    pub(crate) fn admit_gate(
        &self,
        setting: crate::config::MaxFootprint,
    ) -> crate::backpressure::FootprintGate<impl Fn() -> Option<u64>> {
        crate::memory_probe::scan_gate(setting).with_events(self.events.clone())
    }

    /// Resolve this pass's dependency documentation for the repository at `root` and return its
    /// virtual paths, the candidates the walk adds. Empty when `config` does not ask for it.
    pub(crate) fn attach_dep_docs(&self, root: &Path, config: &Config) -> Vec<String> {
        let Some(docs) = crate::deps_docs::for_scan(root, config) else {
            return Vec::new();
        };
        let paths = docs.virtual_paths();
        let _ = self.dep_docs.set(docs);
        paths
    }

    /// The dependency documentation this pass resolved, if it resolved any.
    pub(crate) fn dep_docs(&self) -> Option<&crate::deps_docs::DepDocs> {
        self.dep_docs.get()
    }

    /// The installed file behind the virtual dependency path `rel`, when this pass indexes it.
    pub(crate) fn dep_doc(&self, rel: &str) -> Option<&crate::deps_docs::DepDocFile> {
        if !rel.starts_with(crate::deps_docs::VIRTUAL_ROOT) {
            return None;
        }
        self.dep_docs.get()?.files.get(rel)
    }

    /// Classify `rel` with the `[languages]` overrides layered over built-in detection. A
    /// dependency's documentation is never code: it goes to the document tier whatever its name.
    pub(crate) fn detect_lang(&self, rel: &str) -> Detection {
        if self.dep_doc(rel).is_some() {
            return Detection::Unknown;
        }
        self.lang.detect(Path::new(rel))
    }

    /// `key` as the globs see it: an extra-root file's absolute key is reduced to its path
    /// relative to that root; repo-relative keys pass through.
    fn scoped<'a>(&self, key: &'a str) -> &'a str {
        if self.extra_prefixes.is_empty() || !crate::path::is_external_key(key.as_bytes()) {
            return key;
        }
        // Longest matching root wins, so a root nested inside another is scoped relative to itself.
        self.extra_prefixes
            .iter()
            .filter_map(|p| key.strip_prefix(p.as_str()))
            .min_by_key(|rest| rest.len())
            .unwrap_or(key)
    }

    /// Whether the document embedder embeds now; probed once per scan.
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    pub(crate) fn doc_embedder_ready(&self, config: &crate::config::Config) -> bool {
        *self
            .doc_embedder_ready
            .get_or_init(|| self.retrieval.documents.embedder_ready(config))
    }

    /// `[documents] include/exclude`: may `rel` be indexed as a document.
    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    pub(crate) fn doc_allowed(&self, rel: &str) -> bool {
        self.doc_scope.allows(self.scoped(rel))
    }

    /// `[documents] embed_include/embed_exclude`: may the document at `rel` be embedded.
    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    pub(crate) fn doc_embed_allowed(&self, rel: &str) -> bool {
        self.doc_embed.allows(self.scoped(rel))
    }

    /// `[code_search] embed_include/embed_exclude`: may the source file at `rel` be embedded.
    #[cfg_attr(not(feature = "code-search"), allow(dead_code))]
    pub(crate) fn code_embed_allowed(&self, rel: &str) -> bool {
        self.code_embed.allows(self.scoped(rel))
    }

    /// True when `rel` is dropped by the exclude globs or a skipped submodule root — the shared
    /// gate behind [`Filters::allows`] (files).
    pub(crate) fn excluded(&self, rel: &str) -> bool {
        self.exclude.is_match(rel) || under_submodule(rel, &self.submodule_prefixes)
    }

    /// True when `rel` is excluded whether it names a file or a directory: the file-level
    /// excludes match it and the directory-level set (or a skipped submodule) prunes it. An
    /// explicit `**/generated` constrains files only, so a path it matches may still be a directory
    /// whose files are indexed.
    pub(crate) fn excluded_as_any_kind(&self, rel: &str) -> bool {
        under_submodule(rel, &self.submodule_prefixes) || (self.exclude.is_match(rel) && self.dir_exclude.is_match(rel))
    }

    /// Detach the kind-agnostic exclusion of [`Filters::allows`] as an owned gate.
    pub(crate) fn exclusion_gate(&self) -> ExclusionGate {
        ExclusionGate {
            exclude: self.exclude.clone(),
            dir_exclude: Arc::clone(&self.dir_exclude),
            submodule_prefixes: Arc::clone(&self.submodule_prefixes),
        }
    }

    /// Is `rel` a candidate for extraction? A list-only file is not: it is never read, whichever
    /// pass (full, incremental, staged, revision) asks.
    pub(crate) fn allows(&self, rel: &str) -> bool {
        if self.excluded(rel) || self.list_only.is_match(rel) {
            return false;
        }
        self.include.is_match(rel)
    }

    /// The kind of `rel` when it is list-only: it matches `[scan] list_only`, and the exclude floor,
    /// `[scan] exclude`, a skipped submodule and `[scan] include` all admit it. A file those drop
    /// stays invisible (credentials must not even be listed).
    pub(crate) fn listed_kind(&self, rel: &str) -> Option<ListKind> {
        (self.list_only.is_match(rel) && !self.excluded(rel) && self.include.is_match(rel)).then(|| kind_of(rel))
    }

    /// [`Filters::listed_kind`] for a path relative to an `extra_roots` entry: globs only, no
    /// submodule prefixes.
    pub(crate) fn listed_kind_in_extra_root(&self, rel_to_extra_root: &str) -> Option<ListKind> {
        (self.list_only.is_match(rel_to_extra_root)
            && !self.exclude.is_match(rel_to_extra_root)
            && self.include.is_match(rel_to_extra_root))
        .then(|| kind_of(rel_to_extra_root))
    }

    /// [`Filters::allows`] for a path relative to an `extra_roots` entry: globs only. Submodule
    /// roots are repo-relative, so they say nothing about a tree outside the repository.
    pub(crate) fn allows_in_extra_root(&self, rel_to_extra_root: &str) -> bool {
        !self.exclude.is_match(rel_to_extra_root)
            && !self.list_only.is_match(rel_to_extra_root)
            && self.include.is_match(rel_to_extra_root)
    }

    /// Directory gate. A directory is kept iff it is NOT matched by the directory-level exclude
    /// set and not under a skipped submodule root. Include globs are irrelevant for directories
    /// (they match files), so only the exclude set + submodule pruning apply.
    ///
    /// Used by the watcher to decide which directories to register an inotify watch on (Linux), so
    /// permission-denied or excluded trees are never handed to inotify, and which directory events
    /// to forward for expansion (every host). Matching against `dir_exclude` rather than `exclude`
    /// is what makes it drop `node_modules` itself and not merely `node_modules/react` — before
    /// this the watcher watched every excluded tree's root. The scan walk shares the rule through
    /// [`DirPruner`], which needs an owned `'static` gate and therefore calls `dir_allowed`
    /// directly.
    pub fn allows_dir(&self, rel: &str) -> bool {
        dir_allowed(rel, &self.dir_exclude, &self.submodule_prefixes)
    }

    /// Detach a `'static`, `Send + Sync` directory gate for `WalkBuilder::filter_entry`, which
    /// cannot borrow `Filters`. `base` is the directory the walk was rooted at when candidate keys
    /// are repo-relative (the primary walk), or `None` when they are absolute (extra roots).
    pub(crate) fn dir_pruner(&self, base: Option<&Path>) -> DirPruner {
        DirPruner {
            dir_exclude: Arc::clone(&self.dir_exclude),
            submodule_prefixes: Arc::clone(&self.submodule_prefixes),
            base: base.map(Path::to_path_buf),
        }
    }

    /// Directory gate for an `extra_roots` walk rooted at `extra_root`: directories are matched by
    /// their path relative to that root, so an absolute prefix containing `build` or `out` cannot
    /// drop the whole root.
    pub(crate) fn dir_pruner_for_extra_root(&self, extra_root: &Path) -> DirPruner {
        DirPruner {
            dir_exclude: Arc::clone(&self.dir_exclude),
            submodule_prefixes: Arc::from([] as [String; 0]),
            base: Some(extra_root.to_path_buf()),
        }
    }
}

/// The path-only part of [`Filters`] that says a path is never indexed: the exclude globs and the
/// skipped submodule roots. Owned and `Send + Sync`, so the watcher's debouncer callback can drop
/// such events before they are queued; it does no I/O.
#[derive(Clone)]
pub struct ExclusionGate {
    exclude: globset::GlobSet,
    dir_exclude: Arc<globset::GlobSet>,
    submodule_prefixes: Arc<[String]>,
}

impl ExclusionGate {
    /// The gate sees no file kind, so a path is dropped only when it is excluded as a file and as a
    /// directory (see `Filters::excluded_as_any_kind`).
    pub fn excludes(&self, rel: &str) -> bool {
        under_submodule(rel, &self.submodule_prefixes) || (self.exclude.is_match(rel) && self.dir_exclude.is_match(rel))
    }
}

/// True when `rel` is a skipped submodule root or lives under one. `prefixes` carry the trailing
/// `/`, so the root itself is the "one shorter, same bytes" case.
fn under_submodule(rel: &str, prefixes: &[String]) -> bool {
    prefixes
        .iter()
        .any(|p| rel.starts_with(p.as_str()) || (p.len() == rel.len() + 1 && p.starts_with(rel)))
}

fn dir_allowed(rel: &str, dir_exclude: &globset::GlobSet, submodule_prefixes: &[String]) -> bool {
    !dir_exclude.is_match(rel) && !under_submodule(rel, submodule_prefixes)
}

/// Directory-level projection of the exclude patterns, built **only** from the `P/**` family:
/// each such pattern is kept, and is also added with the suffix stripped (`**/node_modules/**` →
/// `**/node_modules`), because `P/**` matches paths *beneath* `P` but never `P` itself.
///
/// **Why this is candidate-set-preserving, by construction.** `P/**` excludes every file beneath
/// `P`, so refusing to descend into directory `P` removes only paths [`Filters::allows`] would have
/// rejected one stat later. The index is byte-identical; only the walk is cheaper. (That is the
/// whole point — a non-gitignored `node_modules` used to be traversed and stat'd in full before
/// every one of its files was thrown away.)
///
/// **Why patterns without the `/**` suffix are deliberately dropped.** Such a pattern constrains
/// files, not subtrees: `**/generated` matches the directory `a/generated` but not the file
/// `a/generated/x.rs`, which is therefore indexed today. Pruning that directory would silently
/// delete real files from the index — trading a memory fix for a data-loss bug — so the directory
/// gate simply never sees those patterns. `Filters::allows` still applies the full set to files, so
/// nothing stops being excluded that was excluded before.
///
/// This is also why the watcher shares this set rather than the file-level one: gating inotify
/// registration on `**/generated` made it blind to changes under a directory it was indexing.
fn dir_exclude_patterns(patterns: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(patterns.len() * 2);
    for p in patterns {
        let Some(stem) = p.strip_suffix("/**") else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        out.push(p.clone());
        out.push(stem.to_string());
    }
    out
}

/// Owned, `'static` directory gate for `WalkBuilder::filter_entry` (which demands
/// `Fn(&DirEntry) -> bool + Send + Sync + 'static` and so cannot borrow [`Filters`]). Cloned out of
/// a `Filters` by `Filters::dir_pruner`; every field is a refcount bump.
pub struct DirPruner {
    dir_exclude: Arc<globset::GlobSet>,
    submodule_prefixes: Arc<[String]>,
    base: Option<PathBuf>,
}

impl DirPruner {
    /// Should the walker descend into / yield `dent`? **Only directories are ever pruned** —
    /// files fall through to the unchanged per-file [`Filters::allows`] gate, which is also where
    /// the include globs live.
    pub(crate) fn keep(&self, dent: &ignore::DirEntry) -> bool {
        // Depth 0 is the walk root, whose relative path is `""`; pruning it would empty the scan ~keep
        // for a repo that happens to be named `target`. ~keep
        if dent.depth() == 0 {
            return true;
        }
        if !dent.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            return true;
        }
        let path = dent.path();
        if dent.path_is_symlink() && dent.file_name().to_str().is_some_and(|name| name.starts_with("bazel-")) {
            return false;
        }
        let candidate = match &self.base {
            Some(base) => match path.strip_prefix(base) {
                Ok(rel) => rel,
                Err(_) => return true,
            },
            None => path,
        };
        let Some(rel) = candidate.to_str() else {
            return true;
        };
        #[cfg(windows)]
        let rel_owned = rel.replace('\\', "/");
        #[cfg(windows)]
        let rel = rel_owned.as_str();
        if rel.is_empty() {
            return true;
        }
        dir_allowed(rel, &self.dir_exclude, &self.submodule_prefixes)
    }
}

/// Compile `patterns` (already expanded) into one set; a bad glob is a scan error, never dropped.
fn compile_globs<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Result<globset::GlobSet, ScanError> {
    let mut b = globset::GlobSetBuilder::new();
    for p in patterns {
        let g = globset::Glob::new(p).map_err(|e| ScanError::BadGlob(format!("{p:?}: {e}")))?;
        b.add(g);
    }
    b.build().map_err(|e| ScanError::BadGlob(format!("{e}")))
}

/// Single source of truth for the `ignore` crate's walk configuration. Both the full-scan
/// `walk_candidates` and the incremental `IndexFilter` build their walkers here so the gitignore /
/// git-exclude / hidden semantics stay identical between a full scan and a watcher batch.
pub fn ignore_walk_builder(dir: &Path, respect_gitignore: bool, follow_links: bool) -> WalkBuilder {
    let mut b = WalkBuilder::new(dir);
    b.standard_filters(respect_gitignore)
        .follow_links(follow_links)
        .git_ignore(respect_gitignore)
        .git_exclude(respect_gitignore)
        .hidden(false);
    b
}

/// Indexability oracle for the **incremental** path (watcher + `scan_paths`), matching what a full
/// scan would index. A full scan keeps a file iff it passes the include/exclude globs (`Filters`)
/// AND survives the `ignore` crate's gitignore walk (`walk_candidates`). `IndexFilter` reproduces
/// both layers per-path so a watcher batch never indexes — or wakes on — a path the full scan
/// would drop.
///
/// The gitignore layer honors the **full nested `.gitignore` hierarchy** (not just the repo-root
/// file) by composing per-directory shallow walks via the `ignore` crate's own engine: a path is
/// gitignore-allowed iff every path segment, from the repo root down, is yielded as a non-ignored
/// child of its parent directory. A per-instance memo caches each directory's allowed-children set,
/// so a batch touching K distinct directories costs at most K `max_depth(1)` walks. Composing
/// level-by-level correctly rejects a path whose *ancestor* directory is itself gitignored — the
/// case a single flat `Gitignore` matcher gets wrong — while each level still reads the ignore
/// files of its parent directories, so a root `*.log` rule reaches `sub/x.log`.
pub struct IndexFilter {
    pub(crate) filters: Filters,
    root: PathBuf,
    respect_gitignore: bool,
    /// Mirror of `config.scan.follow_symlinks`. Threaded into the per-directory shallow walks so the
    /// incremental path resolves symlinked children the same way a full scan's `walk_candidates` does.
    follow_links: bool,
    /// dir → set of its non-ignored immediate children (absolute paths). `RefCell` because the
    /// memo is filled lazily during the otherwise-`&self` `is_indexable` check; the filter is only
    /// ever driven from a single thread (the watcher loop / the `scan_paths` filter loop).
    allowed_children: RefCell<AHashMap<PathBuf, AHashSet<PathBuf>>>,
}

impl IndexFilter {
    pub fn new(root: &Path, config: &Config, retrieval: crate::scan_retrieval::Retrieval) -> Result<Self, ScanError> {
        let submodule_roots = submodule_roots_for_source(root, &ScanSource::WorkingTree);
        let filters = Filters::build(config, submodule_roots, retrieval)?;
        Ok(Self {
            filters,
            root: root.to_path_buf(),
            respect_gitignore: config.scan.respect_gitignore,
            follow_links: config.scan.follow_symlinks,
            allowed_children: RefCell::new(AHashMap::new()),
        })
    }

    /// Drop every cached directory listing. The watcher reuses one `IndexFilter` across batches
    /// (so submodule discovery / globset compilation happens once); clearing between batches makes
    /// a freshly-added or edited `.gitignore` take effect on the next batch.
    pub fn clear_cache(&self) {
        self.allowed_children.borrow_mut().clear();
    }

    /// Cheap, path-only glob/submodule gate (no filesystem I/O). Mirrors `Filters::allows`. Use for
    /// **deleted** paths (a vanished file can't be gitignore-walked, but a previously-indexed file
    /// must still be forwarded for pruning) and as the first gate everywhere else.
    pub fn allows_glob(&self, rel: &str) -> bool {
        self.filters.allows(rel)
    }

    /// The exclusion half of the glob gate, owned, for the watcher's debouncer callback.
    pub fn exclusion_gate(&self) -> Arc<ExclusionGate> {
        Arc::new(self.filters.exclusion_gate())
    }

    /// Path-only and kind-agnostic: is `rel` excluded as a file and as a directory?
    pub fn excluded(&self, rel: &str) -> bool {
        self.filters.excluded_as_any_kind(rel)
    }

    /// Borrow the underlying glob/submodule filters — `run_candidates` needs them and they were
    /// already compiled when this `IndexFilter` was built, so there is no reason to build a second
    /// `Filters`.
    pub fn filters(&self) -> &Filters {
        &self.filters
    }

    /// Make the pass validate the blob of a file it would skip as unchanged, instead of trusting
    /// the blob for existing.
    pub(crate) fn verify_blobs(&mut self) {
        self.filters.verify_blobs = true;
    }

    /// Report this pass's admission waits to `events` instead of the process default.
    pub(crate) fn set_events(&mut self, events: crate::events::Sink) {
        self.filters.events = events;
    }

    /// Repo-relative, forward-slash path for `abs`, or `None` when `abs` is outside the root.
    fn rel_of(&self, abs: &Path) -> Option<String> {
        let rel = abs.strip_prefix(&self.root).ok()?;
        let rel = rel.to_string_lossy().replace('\\', "/");
        if rel.is_empty() { None } else { Some(rel) }
    }

    /// Would a full scan index `abs`? Applies the glob gate, then (when `respect_gitignore`) the
    /// nested-gitignore walk. Assumes `abs` exists; callers handle deletions via `allows_glob`.
    pub fn is_indexable(&self, abs: &Path) -> bool {
        let Some(rel) = self.rel_of(abs) else {
            return false;
        };
        if !self.filters.allows(&rel) {
            return false;
        }
        if !self.is_regular_file(abs) {
            return false;
        }
        if !self.respect_gitignore {
            return true;
        }
        self.gitignore_allows(abs)
    }

    /// Whether the watcher should watch the directory `abs` (Linux) and forward it for expansion
    /// when it appears under a new name: the directory a full scan would descend into, by the same
    /// exclude globs, submodule roots and (when respected) `.gitignore` rules. A directory created
    /// under `target/` or `node_modules/` is not; watching every one cost an inotify watch and a
    /// debouncer root per directory ever created, none ever removed.
    pub fn is_watchable_dir(&self, abs: &Path) -> bool {
        let Some(rel) = self.rel_of(abs) else {
            return false;
        };
        if rel.split('/').any(|part| part == crate::config::BASEMIND_DIR) || !self.filters.allows_dir(&rel) {
            return false;
        }
        let is_dir = if self.follow_links {
            std::fs::metadata(abs).is_ok_and(|meta| meta.is_dir())
        } else {
            std::fs::symlink_metadata(abs).is_ok_and(|meta| meta.is_dir())
        };
        is_dir && (!self.respect_gitignore || self.gitignore_allows(abs))
    }

    /// `dir` and every directory beneath it that a full scan would descend into, walked with the
    /// same gitignore and exclude rules. The Linux watcher arms each one: a directory renamed or
    /// moved into the tree arrives with its subdirectories and no event names them.
    #[cfg(any(target_os = "linux", test, feature = "test-support"))]
    pub fn subtree_dirs(&self, dir: &Path) -> Vec<PathBuf> {
        let pruner = self.filters.dir_pruner(Some(&self.root));
        ignore_walk_builder(dir, self.respect_gitignore, self.follow_links)
            .filter_entry(move |dent| pruner.keep(dent))
            .build()
            .flatten()
            .filter(|dent| dent.file_type().is_some_and(|kind| kind.is_dir()))
            .map(ignore::DirEntry::into_path)
            .collect()
    }

    /// The full scan only yields regular files (`dent.file_type().is_file()`), and never follows a
    /// link unless `follow_symlinks` is set. Mirror both: without it, no path component below the
    /// root may be a symlink (a tracked `notes.md -> ~/.ssh/id_rsa`, a `link -> /etc` directory, or
    /// `x.rs -> /dev/zero` must not be read); with it, the resolved target must be a regular file.
    fn is_regular_file(&self, abs: &Path) -> bool {
        if self.follow_links {
            return std::fs::metadata(abs).is_ok_and(|m| m.is_file());
        }
        let Ok(rel) = abs.strip_prefix(&self.root) else {
            return false;
        };
        let mut cur = self.root.clone();
        let mut last_is_file = false;
        for comp in rel.components() {
            cur.push(comp.as_os_str());
            let Ok(meta) = std::fs::symlink_metadata(&cur) else {
                return false;
            };
            if meta.file_type().is_symlink() {
                return false;
            }
            last_is_file = meta.is_file();
        }
        last_is_file
    }

    /// Walk the path's segments root→leaf; reject as soon as a segment is a gitignored child of its
    /// parent. Memoized per directory.
    fn gitignore_allows(&self, abs: &Path) -> bool {
        let Ok(rel) = abs.strip_prefix(&self.root) else {
            return false;
        };
        let mut cur = self.root.clone();
        for comp in rel.components() {
            let child = cur.join(comp.as_os_str());
            {
                let mut memo = self.allowed_children.borrow_mut();
                let allowed = memo
                    .entry(cur.clone())
                    .or_insert_with(|| shallow_allowed_children(&cur, self.respect_gitignore, self.follow_links));
                if !allowed.contains(&child) {
                    return false;
                }
            }
            cur = child;
        }
        true
    }
}

/// Non-ignored immediate children (files and directories) of `dir`, as absolute paths, per the
/// `ignore` crate. The walk reads the ignore files of `dir`'s parents (up to the repository root),
/// so a rule declared above `dir` applies to its children; `max_depth(1)` lists children without
/// descending.
fn shallow_allowed_children(dir: &Path, respect_gitignore: bool, follow_links: bool) -> AHashSet<PathBuf> {
    let mut set = AHashSet::new();
    let walker = ignore_walk_builder(dir, respect_gitignore, follow_links)
        .max_depth(Some(1))
        .build();
    for dent in walker.flatten() {
        let p = dent.path();
        if p == dir {
            continue;
        }
        set.insert(p.to_path_buf());
    }
    set
}

#[cfg(test)]
#[path = "scanner_filter_tests.rs"]
mod tests;
