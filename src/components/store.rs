//! Read-only component stores: pre-seeded roots searched before the writable cache.
//!
//! An image build installs components as root and the service then runs as another user, so a store
//! is not owned by the current user and must never be written. A store is trusted for what it holds,
//! never for where it is: a component found in one is verified against the embedded lock (manifest
//! digest, identity, size, SHA-256, signature) before it is used, the verified stamp is off, and
//! nothing in a store is created, tightened or written. A store is also required to be out of reach
//! of every other user, so verification cannot be raced: its directory, every parent of it and every
//! entry of a component's object are owned by the current user or root and are not writable by group
//! or others.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use alef_component_runtime::{ArtifactCache, ComponentLockEntry, SignaturePolicy, TrustPolicy};
use anyhow::{Context, Result};

/// A URL no store install can use: a store only verifies, and a `file://` lock URL would otherwise
/// let a damaged object be reinstalled over the read-only store.
pub const NO_INSTALL_URL: &str = "basemind-store:read-only";

/// One read-only store: its vetted path and a cache that only verifies from it.
pub struct StoreRoot {
    pub path: PathBuf,
    cache: ArtifactCache,
}

/// Where a component is served from.
#[derive(Clone)]
pub enum Route {
    /// No store holds it: the writable cache serves it (and installs it when missing).
    Cache,
    /// A store holds a verified copy.
    Store(Arc<StoreRoot>),
    /// A store holds a copy that is unsafe or fails verification; it is never used and the
    /// component is not looked up elsewhere, so a corrupt store image cannot silently fall back to
    /// the network.
    Rejected {
        /// The store whose copy failed.
        store: PathBuf,
        /// Why it failed, in the words of the check that refused it.
        reason: String,
    },
}

/// The stores of a registry, in search order, and the answer for each component.
///
/// The answer is computed once per component, so a library in a store is hashed once per process.
#[derive(Default)]
pub struct Stores {
    roots: Vec<Arc<StoreRoot>>,
    routes: Mutex<HashMap<String, Arc<OnceLock<Route>>>>,
}

impl Stores {
    /// A registry with no stores: every component comes from the writable cache.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Build the stores `dirs`, verifying every component against `lock`.
    ///
    /// # Errors
    ///
    /// When a store cannot be resolved or is not private to this machine's users, when the embedded
    /// lock is rejected, or when `SignaturePolicy::Require` finds it unsigned.
    pub fn open(
        lock: &alef_component_runtime::ComponentLock,
        dirs: &[PathBuf],
        signatures: SignaturePolicy,
    ) -> Result<Self> {
        let mut roots = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let path = vet_root(dir)?;
            let cache = ArtifactCache::new(path.clone(), TrustPolicy::EmbeddedKeys(lock.public_keys.clone()))
                .with_signature_policy(signatures)
                .offline(true)
                .with_url_override(|_| NO_INSTALL_URL.to_owned())
                .with_verified_stamp(false);
            roots.push(Arc::new(StoreRoot { path, cache }));
        }
        if roots.is_empty() {
            return Ok(Self::empty());
        }
        Ok(Self {
            roots,
            routes: Mutex::new(HashMap::new()),
        })
    }

    /// The store directories, in search order.
    #[must_use]
    pub fn paths(&self) -> Vec<&Path> {
        self.roots.iter().map(|root| root.path.as_path()).collect()
    }

    /// Whether no store is configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Where `component` is served from, verified against `entry`.
    #[must_use]
    pub fn route(&self, component: &str, entry: &ComponentLockEntry) -> Route {
        if self.roots.is_empty() {
            return Route::Cache;
        }
        let cell = {
            let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(routes.entry(component.to_owned()).or_default())
        };
        cell.get_or_init(|| self.resolve(component, entry)).clone()
    }

    fn resolve(&self, component: &str, entry: &ComponentLockEntry) -> Route {
        for root in &self.roots {
            match root.serve(component, entry) {
                Ok(false) => {}
                Ok(true) => return Route::Store(Arc::clone(root)),
                Err(error) => {
                    return Route::Rejected {
                        store: root.path.clone(),
                        reason: format!("{error:#}"),
                    };
                }
            }
        }
        Route::Cache
    }
}

impl StoreRoot {
    /// Whether this store holds `component`, after vetting and verifying the copy.
    ///
    /// # Errors
    ///
    /// When the store holds a copy that another user could replace or that fails verification.
    fn serve(&self, component: &str, entry: &ComponentLockEntry) -> Result<bool> {
        let object = self.cache.object_path(entry).with_context(|| {
            format!(
                "resolving component `{component}` in the read-only store {}",
                self.path.display()
            )
        })?;
        // The object directory decides presence: a copy that exists but lost its manifest is
        // damaged, not absent, and must not fall back to the cache or a download.
        match std::fs::symlink_metadata(&object) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(anyhow::anyhow!(
                    "component `{component}` in the read-only store {} is not a directory",
                    self.path.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot inspect component `{component}` in the read-only store {}",
                        self.path.display()
                    )
                });
            }
        }
        if let Err(error) = std::fs::symlink_metadata(object.join("component.json")) {
            return Err(error).with_context(|| {
                format!(
                    "component `{component}` in the read-only store {} has no component.json; rebuild \
                     the store or remove it from BASEMIND_COMPONENT_STORE",
                    self.path.display()
                )
            });
        }
        vet_object(&self.path, &object)?;
        self.cache.verify_cached(entry).with_context(|| {
            format!(
                "the copy of component `{component}` in the read-only store {} failed verification; \
                 rebuild the store or remove it from BASEMIND_COMPONENT_STORE",
                self.path.display()
            )
        })?;
        Ok(true)
    }
}

/// Resolve and vet a store directory.
///
/// # Errors
///
/// When it does not exist or is not a directory, or (on Unix) it or one of its parents is owned by
/// a user other than the current one and root, or is writable by group or others.
pub fn vet_root(path: &Path) -> Result<PathBuf> {
    let root = path
        .canonicalize()
        .with_context(|| format!("resolving the read-only component store {}", path.display()))?;
    anyhow::ensure!(
        root.is_dir(),
        "the read-only component store {} is not a directory",
        root.display()
    );
    imp::vet_directories(&root)?;
    Ok(root)
}

/// Vet the object of a component: the store's `sha256` directory and everything inside `object`.
fn vet_object(root: &Path, object: &Path) -> Result<()> {
    imp::vet_object(root, object)
}

#[cfg(unix)]
mod imp {
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;

    use anyhow::{Context, Result};

    /// Why a path inside a store could be replaced by someone other than the current user or root.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Unsafe {
        ForeignOwner,
        SharedWrite,
    }

    impl Unsafe {
        fn describe(self) -> &'static str {
            match self {
                Self::ForeignOwner => "is owned by a user other than the current user and root",
                Self::SharedWrite => "is writable by group or others",
            }
        }
    }

    /// Why an entry with this `mode` and `owner` is not out of reach of other users, if it is not.
    fn unsafe_entry(mode: u32, owner: u32, user: u32) -> Option<Unsafe> {
        if owner != user && owner != 0 {
            Some(Unsafe::ForeignOwner)
        } else if mode & 0o022 != 0 {
            Some(Unsafe::SharedWrite)
        } else {
            None
        }
    }

    fn refuse(path: &Path, what: &str, reason: &str) -> anyhow::Error {
        anyhow::anyhow!(
            "refusing the read-only component store: {what} {} {reason}, so another user could replace a stored \
             component. Use a store only root or you can write",
            path.display()
        )
    }

    fn check(path: &Path, what: &str, metadata: &std::fs::Metadata) -> Result<()> {
        // SAFETY: `geteuid` takes no arguments, cannot fail and touches no memory.
        let user = unsafe { libc::geteuid() };
        match unsafe_entry(metadata.mode(), metadata.uid(), user) {
            None => Ok(()),
            Some(reason) => Err(refuse(path, what, reason.describe())),
        }
    }

    /// The store directory and each of its parents.
    pub(super) fn vet_directories(root: &Path) -> Result<()> {
        for (index, directory) in root.ancestors().enumerate() {
            let metadata = std::fs::metadata(directory)
                .with_context(|| format!("inspecting the read-only component store path {}", directory.display()))?;
            check(
                directory,
                if index == 0 { "the directory" } else { "its parent" },
                &metadata,
            )?;
        }
        Ok(())
    }

    pub(super) fn vet_object(root: &Path, object: &Path) -> Result<()> {
        let objects = root.join("sha256");
        let metadata = std::fs::symlink_metadata(&objects)
            .with_context(|| format!("inspecting the read-only component store path {}", objects.display()))?;
        check(&objects, "the directory", &metadata)?;
        vet_tree(object)
    }

    fn vet_tree(path: &Path) -> Result<()> {
        let metadata = std::fs::symlink_metadata(path)
            .with_context(|| format!("inspecting the read-only component store path {}", path.display()))?;
        let kind = metadata.file_type();
        if kind.is_symlink() || !(kind.is_dir() || kind.is_file()) {
            return Err(refuse(path, "the entry", "is neither a regular file nor a directory"));
        }
        check(path, "the entry", &metadata)?;
        if kind.is_dir() {
            let entries = std::fs::read_dir(path)
                .with_context(|| format!("reading the read-only component store path {}", path.display()))?;
            for entry in entries {
                vet_tree(&entry?.path())?;
            }
        }
        Ok(())
    }
}

#[cfg(not(unix))]
mod imp {
    use std::path::Path;

    use anyhow::Result;

    pub(super) fn vet_directories(_root: &Path) -> Result<()> {
        Ok(())
    }

    pub(super) fn vet_object(_root: &Path, _object: &Path) -> Result<()> {
        Ok(())
    }
}
