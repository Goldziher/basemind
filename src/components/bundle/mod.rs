//! Offline bundles (#856): one file that carries everything a machine needs to install components
//! and run without the network.
//!
//! `basemind component bundle --out basemind-bundle.tar` writes a deterministic tar: a `bundle.json`
//! manifest (schema version, tool version, the triples, and one row per entry with its archive path,
//! size and SHA-256), the lock the archives belong to (`components.lock.json`), the component
//! archives themselves, and — when asked — model files, Tesseract trained data and the tree-sitter
//! grammar libraries the core would otherwise download.
//!
//! `basemind component install --offline --from basemind-bundle.tar` verifies the whole bundle before
//! it writes anything: the manifest's schema, every entry's path, size and SHA-256, and the pairing of
//! each archive with the lock entry it claims. Only then is each archive handed to alef's install
//! path ([`super::Registry::install_from_bytes`]), which re-checks its size, digest, manifest,
//! identity and Ed25519 signature before the object directory is published. A modified byte anywhere
//! fails the install and leaves the data home as it was.
//!
//! The grammar libraries are valid only for the `tree-sitter-language-pack` version the bundle was
//! built with, so the manifest records it and the install refuses another version instead of caching
//! libraries the pack would never load.

mod archive;
mod build;
mod install;

pub use self::build::build;
pub use self::install::install;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Installed as Placed, Registry, RegistryError, RegistryOptions, Route, install_error, installed, network};
use crate::models::{ModelEntry, TessdataPin};

/// Where this process's Hugging Face cache lives: `BASEMIND_MODEL_CACHE_DIR` from the config when
/// set, else `HF_HUB_CACHE`, else `$HF_HOME/hub`. The read belongs to the root layer — a bundle
/// copies the cache the client reads — so it is not in the engine, whose modules may not read the
/// environment (tests/layering.rs).
#[must_use]
pub fn model_cache_root() -> Option<PathBuf> {
    if let Some(dir) = basemind_engine::config::engine::model_cache_dir() {
        return Some(dir);
    }
    if let Some(dir) = std::env::var_os("HF_HUB_CACHE").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HF_HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join("hub"))
}

/// The manifest schema this build reads and writes.
pub const SCHEMA: u32 = 1;
/// The manifest's path inside the bundle.
pub const MANIFEST: &str = "bundle.json";
/// The lock's path inside the bundle.
pub const LOCK: &str = "components.lock.json";

/// What one bundle entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A component archive, installed through the registry.
    Component,
    /// The lock the component archives belong to.
    Lock,
    /// A file of a Hugging Face model, placed under the model cache root.
    Model,
    /// One `<language>.traineddata`, placed in the tessdata directory.
    Tessdata,
    /// A tree-sitter parser library, placed in the grammar cache.
    Grammar,
}

impl Kind {
    /// The label a report uses.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Lock => "lock",
            Self::Model => "model",
            Self::Tessdata => "tessdata",
            Self::Grammar => "grammar",
        }
    }
}

/// One file the bundle carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// What the file is.
    pub kind: Kind,
    /// The component, preset, language or grammar the file belongs to.
    pub name: String,
    /// The path inside the archive.
    pub path: String,
    /// For data files, where the file goes relative to its directory (model cache, tessdata,
    /// grammar cache). Absent for a component archive and the lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The file's size in bytes.
    pub size: u64,
    /// The file's SHA-256, lowercase hex.
    pub sha256: String,
}

/// The grammar version the bundle's parser libraries belong to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grammars {
    /// The `tree-sitter-language-pack` version the libraries were cached by.
    pub pack_version: String,
}

/// The bundle's index: what it carries, for which platforms, and by which tool it was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The manifest schema ([`SCHEMA`]).
    pub schema_version: u32,
    /// The basemind version that wrote the bundle.
    pub tool_version: String,
    /// The target triples the component archives are built for.
    pub triples: Vec<String>,
    /// The grammar version, when the bundle carries parser libraries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grammars: Option<Grammars>,
    /// Every file, sorted by kind, name and path.
    pub entries: Vec<Entry>,
}

/// Why a bundle could not be built or installed.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// A file could not be read or written.
    #[error("{action} {}: {source}", path.display())]
    Io {
        /// What was being done, in the caller's words.
        action: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The failure.
        source: std::io::Error,
    },
    /// A download failed.
    #[error("fetch {url}: {detail}")]
    Fetch {
        /// The URL.
        url: String,
        /// Why it failed.
        detail: String,
    },
    /// The bundle is refused: a malformed manifest, an entry that does not match, a path that
    /// leaves its directory, or an input the request names and the lock lacks.
    #[error("{0}")]
    Refused(String),
    /// The registry refused the lock or an install.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

impl BundleError {
    fn io(action: &'static str, path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.into(),
            source,
        }
    }

    fn refused(detail: impl Into<String>) -> Self {
        Self::Refused(detail.into())
    }
}

/// The grammar libraries a bundle carries, and the pack version they belong to.
#[derive(Debug, Clone)]
pub struct GrammarSource {
    /// The directory holding the parser libraries (the pack's `libs` directory).
    pub dir: PathBuf,
    /// The `tree-sitter-language-pack` version the libraries were cached by.
    pub pack_version: String,
}

/// One artifact the lock lists, with where it is served from after the release mirror is applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    /// The component's name.
    pub component: String,
    /// The version the lock pins.
    pub version: String,
    /// The target triple the artifact is built for.
    pub target: String,
    /// The archive's size in bytes.
    pub size: u64,
    /// The archive's SHA-256, lowercase hex.
    pub sha256: String,
    /// The SHA-256 of the archive's `component.json`.
    pub manifest_sha256: String,
    /// The URL the archive is served from, after `BASEMIND_RELEASE_BASE_URL`.
    pub url: String,
    /// The archive file name the URL ends in.
    pub file_name: String,
}

/// The registry operations a bundle needs: the whole lock, its artifacts for every platform, and an
/// install of bytes the caller already holds.
impl Registry {
    /// The lock as JSON, the trust root a bundle embeds beside the archives it carries.
    ///
    /// # Errors
    ///
    /// When the lock cannot be serialized.
    pub fn lock_json(&self) -> Result<String, RegistryError> {
        serde_json::to_string(&self.lock).map_err(RegistryError::LockJson)
    }

    /// Every artifact the lock lists, for every target, with the URL the release mirror serves it
    /// from. Unlike [`Self::install`] this does not filter by this process's target: a bundle is
    /// built here and installed elsewhere.
    ///
    /// # Errors
    ///
    /// When an entry's URL names no plain archive file name.
    pub fn archives(&self) -> Result<Vec<Archive>, RegistryError> {
        let mut archives = Vec::with_capacity(self.lock.artifacts.len());
        for entry in &self.lock.artifacts {
            let url = match &self.release_base {
                Some(base) => base.url_for(entry, &self.version).map_err(RegistryError::Refused)?,
                None => entry.url.clone(),
            };
            let file_name = network::archive_name(entry).map_err(RegistryError::Refused)?.to_owned();
            archives.push(Archive {
                component: entry.identity.component.clone(),
                version: entry.identity.version.clone(),
                target: entry.identity.target.clone(),
                size: entry.size,
                sha256: entry.sha256.to_ascii_lowercase(),
                manifest_sha256: entry.manifest_sha256.to_ascii_lowercase(),
                url,
                file_name,
            });
        }
        archives.sort_by(|left, right| {
            left.component
                .cmp(&right.component)
                .then_with(|| left.target.cmp(&right.target))
        });
        Ok(archives)
    }

    /// Install `name` from an archive already in memory, verifying it against the lock exactly as a
    /// download is: size, SHA-256, then the manifest digest, identity and signature before its
    /// object directory is published. Never reaches the network.
    ///
    /// # Errors
    ///
    /// As [`Self::install`], including a digest or signature the archive fails.
    pub fn install_from_bytes(&self, name: &str, bytes: &[u8]) -> Result<Placed, RegistryError> {
        let entry = self.entry(name)?;
        match self.stores.route(name, entry) {
            Route::Rejected { store, reason } => Err(RegistryError::Corrupt {
                name: name.to_owned(),
                place: store.display().to_string(),
                detail: reason,
            }),
            Route::Store(root) => Ok(installed(name, entry, &root.path, true)),
            Route::Cache => {
                let Some(cache) = &self.cache else {
                    return Err(RegistryError::NotInstalled {
                        name: name.to_owned(),
                        reason: self.cache_unavailable_reason(name),
                    });
                };
                cache.verifier.install_from_reader(entry, bytes).map_or_else(
                    |error| Err(install_error(name, error)),
                    |artifact| {
                        Ok(Placed {
                            component: name.to_owned(),
                            version: entry.identity.version.clone(),
                            root: cache.root.clone(),
                            path: artifact.root,
                            digest: entry.sha256.clone(),
                            from_store: false,
                        })
                    },
                )
            }
        }
    }
}

/// What [`build`] should put in the bundle.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// Where to write the bundle.
    pub out: PathBuf,
    /// The triples to carry component archives for.
    pub triples: Vec<String>,
    /// The components to carry; empty carries every component the lock lists for the triples.
    pub components: Vec<String>,
    /// Grammar libraries to carry.
    pub grammars: Option<GrammarSource>,
    /// The models to carry, as `basemind models list` names them.
    pub models: Vec<ModelEntry>,
    /// The cache the models are read from.
    pub model_root: Option<PathBuf>,
    /// The trained data to carry.
    pub tessdata: Vec<TessdataPin>,
    /// The directory the trained data is read from.
    pub tessdata_dir: Option<PathBuf>,
}

/// What [`build`] wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Built {
    /// The bundle path.
    pub out: PathBuf,
    /// Its size in bytes.
    pub bytes: u64,
    /// The manifest it carries.
    pub manifest: Manifest,
}

/// Where [`install`] puts what the bundle carries.
#[derive(Debug, Clone)]
pub struct Target {
    /// The registry options: the component cache, stores, offline switch and — when the embedded
    /// lock holds keys — the keys a bundle's own lock is verified against.
    pub registry: RegistryOptions,
    /// The model cache root; absent refuses a bundle that carries models.
    pub model_root: Option<PathBuf>,
    /// The tessdata directory; absent refuses a bundle that carries trained data.
    pub tessdata_dir: Option<PathBuf>,
    /// The grammar cache directory; absent refuses a bundle that carries parser libraries.
    pub grammar_dir: Option<PathBuf>,
    /// The `tree-sitter-language-pack` version this build would load the libraries with.
    pub pack_version: Option<String>,
}

/// What [`install`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Installed {
    /// The bundle's schema version.
    pub schema_version: u32,
    /// The tool version that wrote it.
    pub tool_version: String,
    /// The triples it carries.
    pub triples: Vec<String>,
    /// Every component installed, in the lock's order.
    pub components: Vec<InstalledComponent>,
    /// Component archives the bundle carries for another platform.
    pub skipped: Vec<String>,
    /// Files written for models, trained data and grammars.
    pub files: Vec<InstalledFile>,
}

/// One component [`install`] placed in the cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledComponent {
    /// The component's name.
    pub name: String,
    /// Its locked version.
    pub version: String,
    /// The target triple it was built for.
    pub target: String,
    /// The cache object directory.
    pub path: String,
    /// The archive's SHA-256.
    pub digest: String,
}

/// One data file [`install`] wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledFile {
    /// What the file is.
    pub kind: &'static str,
    /// The model, language or grammar it belongs to.
    pub name: String,
    /// Where it was written.
    pub path: String,
}

/// The installed bundle's own view of its members: their bytes, and the manifest.
struct Bundle {
    bytes: Vec<u8>,
    members: BTreeMap<String, std::ops::Range<usize>>,
    manifest: Option<Manifest>,
}

impl Bundle {
    fn manifest(&self) -> Result<&Manifest, BundleError> {
        self.manifest
            .as_ref()
            .ok_or_else(|| BundleError::refused(format!("the bundle carries no {MANIFEST}")))
    }

    fn member(&self, path: &str) -> Option<&[u8]> {
        self.members.get(path).map(|range| &self.bytes[range.clone()])
    }
}

/// Reject a relative path that could leave the directory it is joined to: an absolute path, a
/// parent component, a Windows drive or a backslash separator. The bundle's own paths and the
/// destinations a manifest names both go through it.
fn checked_relative<'a>(path: &'a str, entry: &str) -> Result<&'a Path, BundleError> {
    let candidate = Path::new(path);
    let refused = |why: &str| {
        BundleError::refused(format!(
            "bundle entry `{entry}` names `{path}`, which {why}; an entry may only name a path inside \
             the directory it belongs to"
        ))
    };
    if path.is_empty() {
        return Err(refused("is empty"));
    }
    if path.contains('\\') {
        return Err(refused("uses a backslash separator"));
    }
    if path.split('/').any(|part| part == "..") {
        return Err(refused("contains a parent component"));
    }
    if candidate.is_absolute()
        || path.starts_with('/')
        || path.split('/').next().is_some_and(|first| first.contains(':'))
    {
        return Err(refused("is absolute"));
    }
    if !candidate
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(refused("is not a plain relative path"));
    }
    Ok(candidate)
}

/// Write `bytes` beside `path` and rename them into place, so a failed write never leaves a
/// half-written bundle or data file where the next command reads it.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), BundleError> {
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent).map_err(|error| BundleError::io("create the directory", parent, error))?;
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent.unwrap_or_else(|| Path::new(".")))
        .map_err(|error| BundleError::io("create a temporary file for", path, error))?;
    use std::io::Write as _;
    temp.write_all(bytes)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|error| BundleError::io("write", path, error))?;
    temp.persist(path)
        .map(|_| ())
        .map_err(|error| BundleError::io("publish", path, error.error))
}

/// Hash `bytes` as lowercase hex SHA-256.
fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
