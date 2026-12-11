//! Reading and writing the bundle's tar.
//!
//! The tar is the bundle: one regular-file member per manifest entry plus `bundle.json`. Writing is
//! deterministic — members are sorted by kind, name and path, every header carries mode `0644`, uid
//! and gid `0` and mtime `0` — so a second build over the same inputs writes the same bytes.
//!
//! Reading verifies before anything is written: each member's path is a plain relative path, its
//! size and SHA-256 match the manifest, every manifest entry has its member and every member but
//! `bundle.json` has its entry, and no member is a directory, link or device. The manifest is parsed
//! only after the members are hashed, so a malformed manifest cannot steer the reader.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};
use std::path::Path;

use sha2::{Digest as _, Sha256};

use super::{Bundle, BundleError, Entry, Kind, MANIFEST, Manifest};

/// Write `manifest` and its members into a tar, returning the bytes.
///
/// # Errors
///
/// When a member cannot be encoded (an unsafe or unencodable path) or the manifest does not
/// serialize.
pub(super) fn write(manifest: &Manifest, files: &mut [(String, Vec<u8>, Entry)]) -> Result<Vec<u8>, BundleError> {
    files.sort_by(|left, right| {
        left.2
            .kind
            .cmp(&right.2.kind)
            .then_with(|| left.2.name.cmp(&right.2.name))
            .then_with(|| left.2.path.cmp(&right.2.path))
    });
    let manifest_bytes = serde_json::to_vec(manifest)
        .map_err(|error| BundleError::refused(format!("the bundle manifest does not serialize: {error}")))?;
    let mut builder = tar::Builder::new(Vec::new());
    append(&mut builder, MANIFEST, &manifest_bytes)?;
    for (path, bytes, _entry) in files.iter() {
        append(&mut builder, path, bytes)?;
    }
    builder
        .into_inner()
        .map_err(|error| BundleError::io("write the bundle", Path::new(MANIFEST), error))
}

fn append(builder: &mut tar::Builder<Vec<u8>>, path: &str, bytes: &[u8]) -> Result<(), BundleError> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(bytes.len() as u64);
    builder
        .append_data(&mut header, path, bytes)
        .map_err(|error| BundleError::io("write the bundle entry", path, error))
}

/// Read and verify the bundle at `path`.
///
/// # Errors
///
/// [`BundleError::Io`] when the file cannot be read, and [`BundleError::Refused`] naming the member
/// that is unsafe, missing, duplicated, or whose size or SHA-256 differs from the manifest.
pub(super) fn read(path: &Path) -> Result<Bundle, BundleError> {
    let bytes = std::fs::read(path).map_err(|error| BundleError::io("read the bundle", path, error))?;
    let mut members = BTreeMap::new();
    let mut digests: BTreeMap<String, (u64, String)> = BTreeMap::new();
    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut archive = tar::Archive::new(Cursor::new(bytes.as_slice()));
    let entries = archive
        .entries()
        .map_err(|error| BundleError::io("read the bundle", path, error))?;
    for entry in entries {
        let mut entry = entry.map_err(|error| BundleError::io("read the bundle", path, error))?;
        let name = member_name(&entry)?;
        if !entry.header().entry_type().is_file() {
            return Err(BundleError::refused(format!(
                "the bundle holds `{name}`, which is not a regular file; a bundle carries files only"
            )));
        }
        super::checked_relative(&name, &name)?;
        let offset = usize::try_from(entry.raw_file_position()).map_err(|_| {
            BundleError::refused(format!(
                "the bundle member `{name}` is too large to read on this platform"
            ))
        })?;
        let size = entry
            .header()
            .size()
            .map_err(|error| BundleError::io("read the bundle entry size", path, error))?;
        let length = usize::try_from(size)
            .map_err(|_| BundleError::refused(format!("the bundle member `{name}` names an impossible size")))?;
        let end = offset
            .checked_add(length)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| {
                BundleError::refused(format!(
                    "the bundle member `{name}` names {size} bytes past the end of the file"
                ))
            })?;
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let read = entry
                .read(&mut buffer)
                .map_err(|error| BundleError::io("read the bundle entry", path, error))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        let digest = hex::encode(hasher.finalize());
        if members.insert(name.clone(), offset..end).is_some() {
            return Err(BundleError::refused(format!(
                "the bundle carries `{name}` twice; a member appears once"
            )));
        }
        if name == MANIFEST {
            manifest_bytes = Some(bytes[offset..end].to_vec());
        }
        digests.insert(name, (size, digest));
    }
    let manifest_bytes = manifest_bytes.ok_or_else(|| {
        BundleError::refused(format!("the bundle carries no {MANIFEST}; it is not a basemind bundle"))
    })?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| BundleError::refused(format!("{MANIFEST} is not a valid manifest: {error}")))?;
    verify(&manifest, &digests)?;
    Ok(Bundle {
        members,
        manifest: Some(manifest),
        bytes,
    })
}

/// Compare the manifest with what the archive actually holds: every listed entry present with the
/// size and digest it claims, no unlisted member, every path a plain relative path, and no
/// destination that could leave the directory it is joined to.
fn verify(manifest: &Manifest, digests: &BTreeMap<String, (u64, String)>) -> Result<(), BundleError> {
    let mut listed = BTreeMap::new();
    for entry in &manifest.entries {
        super::checked_relative(&entry.path, &entry.path)?;
        if let Some(target) = &entry.target {
            super::checked_relative(target, &entry.path)?;
        }
        if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(BundleError::refused(format!(
                "bundle entry `{}` names `{}` as its SHA-256, which is not a hex digest",
                entry.path, entry.sha256
            )));
        }
        if listed.insert(entry.path.as_str(), entry).is_some() {
            return Err(BundleError::refused(format!(
                "the manifest lists `{}` twice",
                entry.path
            )));
        }
        let Some((size, digest)) = digests.get(&entry.path) else {
            return Err(BundleError::refused(format!(
                "the bundle is missing `{}` ({} `{}`)",
                entry.path,
                entry.kind.label(),
                entry.name
            )));
        };
        if *size != entry.size {
            return Err(BundleError::refused(format!(
                "bundle entry `{}` ({} `{}`) is {size} bytes, not the {} the manifest records",
                entry.path,
                entry.kind.label(),
                entry.name,
                entry.size
            )));
        }
        if !digest.eq_ignore_ascii_case(&entry.sha256) {
            return Err(BundleError::refused(format!(
                "bundle entry `{}` ({} `{}`) has SHA-256 {digest}, not the {} the manifest records; \
                 the bundle was modified or truncated",
                entry.path,
                entry.kind.label(),
                entry.name,
                entry.sha256
            )));
        }
    }
    for name in digests.keys() {
        if name == MANIFEST {
            continue;
        }
        if !listed.contains_key(name.as_str()) {
            return Err(BundleError::refused(format!(
                "the bundle carries `{name}`, which {MANIFEST} does not list"
            )));
        }
    }
    let locks = manifest.entries.iter().filter(|entry| entry.kind == Kind::Lock).count();
    if locks != 1 {
        return Err(BundleError::refused(format!(
            "the manifest lists {locks} lock entries; a bundle carries exactly one"
        )));
    }
    Ok(())
}

/// The member's path as text, refusing one that is not UTF-8 or is empty.
fn member_name(entry: &tar::Entry<'_, impl std::io::Read>) -> Result<String, BundleError> {
    let path = entry
        .path()
        .map_err(|error| BundleError::refused(format!("the bundle holds an unreadable member path: {error}")))?;
    let name = path
        .to_str()
        .ok_or_else(|| BundleError::refused("the bundle holds a member whose path is not UTF-8".to_owned()))?;
    if name.is_empty() {
        return Err(BundleError::refused(
            "the bundle holds a member with an empty path".to_owned(),
        ));
    }
    Ok(name.to_owned())
}
