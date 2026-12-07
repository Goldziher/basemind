//! The writable component cache: where it is, and how private it must be.
//!
//! alef's cache is content-addressed (`<root>/sha256/<archive digest>/`), creates its directories
//! `0700`, and trusts its verified stamp only in a directory the current user owns and group or
//! others cannot write. This module resolves the root once, before alef sees it, so a root some
//! other user could replace is refused with a message naming the fix instead of being used, and a
//! cache under an operator override runs without the stamp because its provenance is unknown.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The cache root in use and whether alef's verified stamp may be trusted under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheRoot {
    pub path: PathBuf,
    /// Whether a `.verified` stamp may stand in for re-hashing an installed archive. Off under an
    /// operator override: the stamp is only as good as the directory that holds it.
    pub stamp: bool,
}

/// Resolve the component cache root: create it private, follow a symlink once, and refuse a
/// directory another user owns or could write.
///
/// `override_root` is `BASEMIND_COMPONENT_CACHE`; `default_root` is `<data home>/components`. Both
/// get the same privacy check; only the override turns the verified stamp off.
///
/// # Errors
///
/// On Unix, when the root cannot be created or resolved, is owned by another user, or is writable
/// by group or others and cannot be tightened to `0700`.
pub fn resolve(default_root: &Path, override_root: Option<&Path>) -> Result<CacheRoot> {
    let (path, stamp) = match override_root {
        Some(path) => (path.to_path_buf(), false),
        None => (default_root.to_path_buf(), true),
    };
    let path = vet_private_root(&path, "component cache", "a cached component")?;
    Ok(CacheRoot { path, stamp })
}

/// Create `path` private and require that it stays private to this user.
///
/// # Errors
///
/// See [`resolve`].
pub fn vet_private_root(path: &Path, what: &str, risk: &str) -> Result<PathBuf> {
    create_private(path).with_context(|| format!("creating the {what} {}", path.display()))?;
    // A symlinked root is resolved once, so the directory vetted here is the one used.
    let path = path
        .canonicalize()
        .with_context(|| format!("resolving the {what} {}", path.display()))?;
    require_private(&path, what, risk)?;
    require_private_ancestors(&path, what, risk)?;
    Ok(path)
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;

    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Why a directory is not private to the current user.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Violation {
    ForeignOwner,
    SharedWrite,
}

#[cfg(unix)]
impl Violation {
    fn describe(self) -> &'static str {
        match self {
            Self::ForeignOwner => "is not owned by the current user",
            Self::SharedWrite => "is writable by group or others",
        }
    }
}

#[cfg(unix)]
fn violation(mode: u32, owner: u32, user: u32) -> Option<Violation> {
    if owner != user {
        Some(Violation::ForeignOwner)
    } else if mode & 0o022 != 0 {
        Some(Violation::SharedWrite)
    } else {
        None
    }
}

#[cfg(unix)]
fn check(path: &Path, what: &str) -> Result<Option<Violation>> {
    use std::os::unix::fs::MetadataExt as _;

    let metadata = std::fs::metadata(path).with_context(|| format!("inspecting the {what} {}", path.display()))?;
    // SAFETY: `geteuid` takes no arguments, cannot fail and touches no memory.
    let user = unsafe { libc::geteuid() };
    Ok(violation(metadata.mode(), metadata.uid(), user))
}

#[cfg(unix)]
fn require_private(path: &Path, what: &str, risk: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let refuse = |reason: &str| {
        anyhow::anyhow!(
            "refusing the {what} {}: it {reason}, so another user could replace {risk}. \
             Use a directory only you can write (`chmod 700 {}`)",
            path.display(),
            path.display()
        )
    };
    match check(path, what)? {
        None => Ok(()),
        Some(Violation::ForeignOwner) => Err(refuse(Violation::ForeignOwner.describe())),
        Some(Violation::SharedWrite) => {
            // Our own directory that is merely shared (a 0775 CI mount): tighten it, and refuse it
            // if that fails, since anything cached there could be replaced by another user.
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
                refuse(Violation::SharedWrite.describe()).context(format!("tightening failed: {error}"))
            })?;
            match check(path, what)? {
                None => Ok(()),
                Some(left) => Err(refuse(left.describe())),
            }
        }
    }
}

/// A component's cache is opened by path, so a parent another user could replace could redirect
/// the whole cache. Every ancestor must be out of reach of other users; unlike the root itself a
/// parent is refused rather than tightened.
#[cfg(unix)]
fn require_private_ancestors(path: &Path, what: &str, risk: &str) -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;

    // Root owns `/`, `/Users` and `/home` on the systems this runs on; an ancestor owned by root
    // and not writable by others is expected, while one another user owns or anyone can write is
    // not.
    // SAFETY: `geteuid` takes no arguments, cannot fail and touches no memory.
    let user = unsafe { libc::geteuid() };
    for parent in path.ancestors().skip(1) {
        let metadata = std::fs::metadata(parent)
            .with_context(|| format!("inspecting the parent of the {what} {}", path.display()))?;
        let reason = if metadata.uid() != user && metadata.uid() != 0 {
            Some("is not owned by the current user or root")
        } else if metadata.mode() & 0o022 != 0 && metadata.mode() & 0o1000 == 0 {
            // A sticky shared directory such as `/tmp` is safe: another user cannot replace a
            // root inside it.
            Some("is writable by group or others")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(anyhow::anyhow!(
                "refusing the {what} {}: its parent {} {reason}, so another user could replace {risk}. \
                 Use a directory under a path only you can write",
                path.display(),
                parent.display()
            ));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn require_private_ancestors(_path: &Path, _what: &str, _risk: &str) -> Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn require_private(_path: &Path, _what: &str, _risk: &str) -> Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// A directory under the repository, so no world-writable parent such as `/tmp` is on its path.
    fn dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(".component-cache-test-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .unwrap()
    }

    #[test]
    fn an_override_runs_without_the_verified_stamp() {
        let parent = dir();
        let root = resolve(&parent.path().join("unused"), Some(&parent.path().join("cache"))).unwrap();
        assert!(!root.stamp);
        assert_eq!(root.path, parent.path().join("cache").canonicalize().unwrap());
    }

    #[test]
    fn the_default_root_keeps_the_stamp_and_is_created_private() {
        let parent = dir();
        let root = resolve(&parent.path().join("components"), None).unwrap();
        assert!(root.stamp);
        let mode = std::fs::metadata(&root.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
    }

    #[test]
    fn a_shared_root_is_tightened() {
        let parent = dir();
        let shared = parent.path().join("cache");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        let root = resolve(&shared, None).unwrap();
        assert!(root.stamp);
        let mode = std::fs::metadata(&shared).unwrap().permissions().mode();
        assert_eq!(mode & 0o022, 0, "{mode:o}");
    }

    #[test]
    fn a_root_another_user_owns_is_refused() {
        if unsafe { libc::geteuid() } == 0 || !Path::new("/usr").is_dir() {
            return;
        }
        let error = resolve(Path::new("/usr"), None).expect_err("a foreign root is refused");
        assert!(format!("{error:#}").contains("not owned"), "{error:#}");
    }
}
