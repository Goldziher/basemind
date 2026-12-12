//! Installing a bundle: verify all of it, then write the component archives through alef and the
//! data files under the directories the caller names.

use std::path::{Path, PathBuf};

use super::{
    BundleError, Installed, InstalledComponent, InstalledFile, Kind, LOCK, Manifest, Registry, SCHEMA, Target, archive,
    checked_relative, write_atomically,
};

/// Install every entry of the bundle at `path`, verifying all of it before the first write.
///
/// Component archives go through [`Registry::install_from_bytes`], which is alef's own verified
/// install path (size, SHA-256, manifest digest, identity and signature) writing only under the
/// component cache. Data files are written under the model cache, tessdata and grammar directories
/// the caller names, never anywhere else. On macOS every written path has `com.apple.quarantine`
/// cleared after a verified unpack; a failure there is a warning, not an install failure.
///
/// # Errors
///
/// [`BundleError::Refused`] naming the entry that failed — a manifest schema this build does not
/// read, a path that leaves its directory, a size or digest that differs, an archive the lock does
/// not list, a grammar version other than this build's — and [`BundleError::Io`],
/// [`BundleError::Registry`] for a refused lock or install.
pub fn install(path: &Path, target: &Target, only: &[String]) -> Result<Installed, BundleError> {
    let bundle = archive::read(path)?;
    let manifest = bundle.manifest()?;
    if manifest.schema_version != SCHEMA {
        return Err(BundleError::refused(format!(
            "{} is a bundle with schema {}; this basemind reads schema {SCHEMA}",
            path.display(),
            manifest.schema_version
        )));
    }
    let lock = bundle.member(LOCK).ok_or_else(|| {
        BundleError::refused(format!(
            "the bundle carries no {LOCK}; every bundle needs the lock its component archives belong to"
        ))
    })?;
    let lock_json =
        std::str::from_utf8(lock).map_err(|error| BundleError::refused(format!("{LOCK} is not UTF-8: {error}")))?;
    let registry = Registry::new(lock_json, &target.registry)?;
    verify_against_lock(manifest, &registry)?;
    if let Some(grammars) = &manifest.grammars {
        let expected = target.pack_version.as_deref().ok_or_else(|| {
            BundleError::refused(format!(
                "the bundle carries grammar libraries for tree-sitter-language-pack {}, but this build \
                 resolves no grammar cache to install them into",
                grammars.pack_version
            ))
        })?;
        if grammars.pack_version != expected {
            return Err(BundleError::refused(format!(
                "the bundle carries grammar libraries for tree-sitter-language-pack {}, but this build \
                 loads {}; build the bundle with this release",
                grammars.pack_version, expected
            )));
        }
    }
    let mut installed = Installed {
        schema_version: manifest.schema_version,
        tool_version: manifest.tool_version.clone(),
        triples: manifest.triples.clone(),
        components: Vec::new(),
        skipped: Vec::new(),
        files: Vec::new(),
    };
    // What the bundle carries decides which directories must exist, and that is answered before the
    // first write: a machine missing one is refused with nothing installed.
    let carries = |kind: Kind| manifest.entries.iter().any(|entry| entry.kind == kind);
    if carries(Kind::Model) && target.model_root.is_none() {
        return Err(BundleError::refused(
            "the bundle carries model files and this machine has no model cache; set \
             BASEMIND_MODEL_CACHE_DIR (or HF_HUB_CACHE) to the cache to fill",
        ));
    }
    if carries(Kind::Tessdata) && target.tessdata_dir.is_none() {
        return Err(BundleError::refused(
            "the bundle carries trained data and this machine has no tessdata directory; set \
             BASEMIND_TESSDATA_DIR",
        ));
    }
    if carries(Kind::Grammar) && target.grammar_dir.is_none() {
        return Err(BundleError::refused(
            "the bundle carries grammar libraries and this machine has no grammar cache",
        ));
    }
    for name in only {
        if !manifest
            .entries
            .iter()
            .any(|entry| entry.kind == Kind::Component && &entry.name == name)
        {
            return Err(BundleError::refused(format!(
                "the bundle carries no component `{name}`; it carries {:?}",
                manifest
                    .entries
                    .iter()
                    .filter(|entry| entry.kind == Kind::Component)
                    .map(|entry| entry.name.as_str())
                    .collect::<Vec<_>>()
            )));
        }
    }
    let mut written = Vec::new();
    let mut carried = 0_usize;
    for entry in manifest.entries.iter().filter(|entry| entry.kind == Kind::Component) {
        carried += 1;
        if !only.is_empty() && !only.iter().any(|name| name == &entry.name) {
            continue;
        }
        let bytes = bundle
            .member(&entry.path)
            .ok_or_else(|| BundleError::refused(format!("the bundle is missing `{}`", entry.path)))?;
        if entry.target.as_deref() != Some(registry.target()) {
            installed.skipped.push(format!(
                "{} ({})",
                entry.name,
                entry.target.as_deref().unwrap_or("no target")
            ));
            continue;
        }
        let placed = registry.install_from_bytes(&entry.name, bytes)?;
        written.push(placed.path.clone());
        installed.components.push(InstalledComponent {
            name: placed.component,
            version: placed.version,
            target: entry.target.clone().unwrap_or_default(),
            path: placed.path.display().to_string(),
            digest: placed.digest,
        });
    }
    if carried > 0 && installed.components.is_empty() {
        return Err(BundleError::refused(format!(
            "the bundle carries no component for this platform ({}); it carries {:?}. Build the bundle \
             with --triple {} on the machine that will install it",
            registry.target(),
            manifest.triples,
            registry.target()
        )));
    }
    for entry in manifest.entries.iter().filter(|entry| entry.kind != Kind::Component) {
        let (root, kind) = match entry.kind {
            Kind::Lock => continue,
            Kind::Model => (
                target.model_root.as_deref().ok_or_else(|| {
                    BundleError::refused(
                        "the bundle carries model files and this machine has no model cache; set \
                         BASEMIND_MODEL_CACHE_DIR (or HF_HUB_CACHE) to the cache to fill",
                    )
                })?,
                Kind::Model,
            ),
            Kind::Tessdata => (
                target.tessdata_dir.as_deref().ok_or_else(|| {
                    BundleError::refused(
                        "the bundle carries trained data and this machine has no tessdata directory; \
                         set BASEMIND_TESSDATA_DIR",
                    )
                })?,
                Kind::Tessdata,
            ),
            Kind::Grammar => (
                target.grammar_dir.as_deref().ok_or_else(|| {
                    BundleError::refused("the bundle carries grammar libraries and this machine has no grammar cache")
                })?,
                Kind::Grammar,
            ),
            Kind::Component => continue,
        };
        let relative = entry
            .target
            .as_deref()
            .ok_or_else(|| BundleError::refused(format!("bundle entry `{}` names no destination", entry.path)))?;
        let destination = root.join(checked_relative(relative, &entry.path)?);
        let bytes = bundle
            .member(&entry.path)
            .ok_or_else(|| BundleError::refused(format!("the bundle is missing `{}`", entry.path)))?;
        write_atomically(&destination, bytes)?;
        written.push(destination.clone());
        installed.files.push(InstalledFile {
            kind: kind.label(),
            name: entry.name.clone(),
            path: destination.display().to_string(),
        });
    }
    clear_quarantine(&written);
    Ok(installed)
}

/// Check each component entry against the lock it is paired with, before anything is written: an
/// archive the lock does not list, a digest or size the lock disagrees with, is a bundle assembled
/// from mismatched parts.
fn verify_against_lock(manifest: &Manifest, registry: &Registry) -> Result<(), BundleError> {
    let archives = registry.archives()?;
    for entry in manifest.entries.iter().filter(|entry| entry.kind == Kind::Component) {
        let target = entry.target.as_deref().unwrap_or_default();
        let archive = archives
            .iter()
            .find(|archive| archive.component == entry.name && archive.target == target)
            .ok_or_else(|| {
                BundleError::refused(format!(
                    "the bundle carries `{}` for `{target}`, which its lock does not list",
                    entry.name
                ))
            })?;
        if archive.sha256 != entry.sha256 || archive.size != entry.size {
            return Err(BundleError::refused(format!(
                "the bundle's `{}` for `{target}` is {} bytes with SHA-256 {}, but the lock it carries \
                 pins {} bytes with SHA-256 {}; the bundle was assembled from mismatched parts",
                entry.name, entry.size, entry.sha256, archive.size, archive.sha256
            )));
        }
    }
    Ok(())
}

/// Clear `com.apple.quarantine` from everything the install wrote. A release binary is notarised,
/// but an archive copied through a browser on the machine that built the bundle is flagged, and the
/// kernel refuses to map a flagged library. The failure is a warning: the install itself succeeded.
#[cfg(target_os = "macos")]
fn clear_quarantine(paths: &[PathBuf]) {
    for path in paths {
        match std::process::Command::new("xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(path)
            .output()
        {
            Ok(output) if output.status.success() => {
                tracing::debug!(path = %path.display(), "cleared com.apple.quarantine");
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                // A path without the attribute is the common case, not a failure worth a warning.
                let missing = stderr.contains("No such xattr") || stderr.contains("No such file");
                if !missing {
                    tracing::warn!(path = %path.display(), %stderr, "could not clear com.apple.quarantine");
                }
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "could not run xattr to clear com.apple.quarantine");
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn clear_quarantine(_paths: &[PathBuf]) {}
