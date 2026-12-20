//! Building an offline bundle: collect the archives, models, trained data and grammar libraries,
//! check each against the digest that pins it, and write the deterministic tar.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{
    Archive, Built, BundleError, Entry, Grammars, Kind, LOCK, Manifest, Registry, Request, SCHEMA, archive, sha256,
    write_atomically,
};
use crate::models::CachedFile;

/// The largest archive the builder will download in one piece.
const MAX_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Build a bundle into `request.out`.
///
/// Every component archive is downloaded through the registry's URL (the release mirror when one is
/// set, a `file://` directory included) and checked against the lock's size and SHA-256 before it is
/// added; a missing or mismatched entry is an error naming it, so a bundle is never silently partial.
/// The tar is deterministic: entries are sorted, timestamps and ownership are zero, and a second run
/// over the same inputs writes the same bytes.
///
/// # Errors
///
/// [`BundleError::Refused`] naming a triple, component, model, language or grammar the inputs
/// cannot supply, [`BundleError::Fetch`] for a failed download, [`BundleError::Io`] for a file
/// failure, and [`BundleError::Registry`] when the lock itself is refused.
pub fn build(registry: &Registry, request: &Request) -> Result<Built, BundleError> {
    if request.triples.is_empty() {
        return Err(BundleError::refused(
            "a bundle needs at least one target triple; pass --triple or build on a supported platform",
        ));
    }
    let mut files: Vec<(String, Vec<u8>, Entry)> = Vec::new();
    let archives = registry.archives()?;
    let triples: BTreeSet<&str> = request.triples.iter().map(String::as_str).collect();
    let wanted: BTreeSet<&str> = request.components.iter().map(String::as_str).collect();
    for triple in &triples {
        if !archives.iter().any(|archive| archive.target == *triple) {
            return Err(BundleError::refused(format!(
                "the lock publishes no component for target `{triple}`; it lists {:?}",
                known_targets(&archives)
            )));
        }
    }
    if let Some(name) = request.components.iter().find(|name| {
        !archives
            .iter()
            .any(|archive| archive.component.as_str() == name.as_str())
    }) {
        return Err(BundleError::refused(format!(
            "the lock names no component `{name}`; it lists {:?}",
            registry.components()
        )));
    }
    let mut selected: Vec<&Archive> = archives
        .iter()
        .filter(|archive| triples.contains(archive.target.as_str()))
        .filter(|archive| wanted.is_empty() || wanted.contains(archive.component.as_str()))
        .collect();
    selected.sort_by(|left, right| {
        left.component
            .cmp(&right.component)
            .then_with(|| left.target.cmp(&right.target))
    });
    for archive in &selected {
        let bytes = download(&archive.url, registry.is_offline())?;
        if bytes.len() as u64 != archive.size {
            return Err(BundleError::refused(format!(
                "component `{}` for `{}`: {} returned {} bytes, not the locked {}",
                archive.component,
                archive.target,
                archive.url,
                bytes.len(),
                archive.size
            )));
        }
        let digest = sha256(&bytes);
        if digest != archive.sha256 {
            return Err(BundleError::refused(format!(
                "component `{}` for `{}`: {} returned SHA-256 {digest}, not the locked {}",
                archive.component, archive.target, archive.url, archive.sha256
            )));
        }
        files.push((
            format!("components/{}/{}", archive.target, archive.file_name),
            bytes,
            Entry {
                kind: Kind::Component,
                name: archive.component.clone(),
                path: format!("components/{}/{}", archive.target, archive.file_name),
                target: Some(archive.target.clone()),
                size: archive.size,
                sha256: digest,
            },
        ));
    }
    let lock = registry.lock_json()?.into_bytes();
    files.push((
        LOCK.to_owned(),
        lock.clone(),
        Entry {
            kind: Kind::Lock,
            name: LOCK.to_owned(),
            path: LOCK.to_owned(),
            target: None,
            size: lock.len() as u64,
            sha256: sha256(&lock),
        },
    ));
    if !request.models.is_empty() {
        let root = request.model_root.as_deref().ok_or_else(|| {
            BundleError::refused(
                "--with-models needs a model cache directory; set BASEMIND_MODEL_CACHE_DIR to the cache \
                 `basemind models prefetch` filled",
            )
        })?;
        for cached in crate::models::cached_files(&request.models, root)
            .map_err(|error| BundleError::refused(format!("{error}")))?
        {
            push_data(&mut files, root, &cached)?;
        }
    }
    for pin in &request.tessdata {
        let dir = request.tessdata_dir.as_deref().ok_or_else(|| {
            BundleError::refused(
                "--with-tessdata needs a tessdata directory; set BASEMIND_TESSDATA_DIR to the directory \
                 `basemind models prefetch --ocr` filled",
            )
        })?;
        let file = format!("{}.traineddata", pin.language);
        let path = dir.join(&file);
        let bytes = std::fs::read(&path).map_err(|error| {
            BundleError::io("read the trained data", &path, error).into_message(format!(
                "run `basemind models prefetch --ocr {}` on a connected machine first",
                pin.language
            ))
        })?;
        if bytes.len() as u64 != pin.size || sha256(&bytes) != pin.sha256 {
            return Err(BundleError::refused(format!(
                "{} is not the pinned {} trained data (size {}, SHA-256 {}); run \
                 `basemind models prefetch --ocr {}` to replace it",
                path.display(),
                pin.language,
                pin.size,
                pin.sha256,
                pin.language
            )));
        }
        files.push((
            format!("tessdata/{file}"),
            bytes.clone(),
            Entry {
                kind: Kind::Tessdata,
                name: pin.language.clone(),
                path: format!("tessdata/{file}"),
                target: Some(file),
                size: bytes.len() as u64,
                sha256: sha256(&bytes),
            },
        ));
    }
    let mut grammars = None;
    if let Some(source) = &request.grammars {
        let mut names: Vec<String> = std::fs::read_dir(&source.dir)
            .map_err(|error| BundleError::io("read the grammar cache", &source.dir, error))?
            .flatten()
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        if names.is_empty() {
            return Err(BundleError::refused(format!(
                "no grammar libraries are cached in {}; run `basemind lang install` there first, or drop --with-grammars",
                source.dir.display()
            )));
        }
        names.sort();
        for name in names {
            let path = source.dir.join(&name);
            let bytes =
                std::fs::read(&path).map_err(|error| BundleError::io("read a grammar library", &path, error))?;
            files.push((
                format!("grammars/{name}"),
                bytes.clone(),
                Entry {
                    kind: Kind::Grammar,
                    name: name.clone(),
                    path: format!("grammars/{name}"),
                    target: Some(name),
                    size: bytes.len() as u64,
                    sha256: sha256(&bytes),
                },
            ));
        }
        grammars = Some(Grammars {
            pack_version: source.pack_version.clone(),
        });
    }
    let mut entries: Vec<Entry> = files.iter().map(|(_, _, entry)| entry.clone()).collect();
    entries.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.path.cmp(&right.path))
    });
    let manifest = Manifest {
        schema_version: SCHEMA,
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
        triples: triples.iter().map(|triple| (*triple).to_owned()).collect(),
        grammars,
        entries,
    };
    let bytes = archive::write(&manifest, &mut files)?;
    write_atomically(&request.out, &bytes)?;
    Ok(Built {
        out: request.out.clone(),
        bytes: bytes.len() as u64,
        manifest,
    })
}

fn push_data(files: &mut Vec<(String, Vec<u8>, Entry)>, root: &Path, cached: &CachedFile) -> Result<(), BundleError> {
    let path = root.join(&cached.relative);
    let bytes = std::fs::read(&path).map_err(|error| BundleError::io("read a model file", &path, error))?;
    let relative = cached.relative.to_string_lossy().replace('\\', "/");
    files.push((
        format!("models/{relative}"),
        bytes.clone(),
        Entry {
            kind: Kind::Model,
            name: cached.model.clone(),
            path: format!("models/{relative}"),
            target: Some(relative),
            size: bytes.len() as u64,
            sha256: sha256(&bytes),
        },
    ));
    Ok(())
}

/// Read the archive at `url`: a `file://` path directly, anything else over HTTPS through the
/// process's proxy settings. Offline mode refuses a non-local URL rather than attempting it.
fn download(url: &str, offline: bool) -> Result<Vec<u8>, BundleError> {
    if let Some(path) = file_url(url) {
        return std::fs::read(&path).map_err(|error| BundleError::io("read the archive", &path, error));
    }
    if offline {
        return Err(BundleError::Fetch {
            url: url.to_owned(),
            detail: "BASEMIND_OFFLINE is set and the archive is not in a local file:// mirror; copy the \
                     release mirror to this machine and set BASEMIND_RELEASE_BASE_URL to it"
                .to_owned(),
        });
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(300)))
        .build()
        .into();
    let response = agent.get(url).call().map_err(|error| BundleError::Fetch {
        url: url.to_owned(),
        detail: error.to_string(),
    })?;
    response
        .into_body()
        .with_config()
        .limit(MAX_DOWNLOAD_BYTES)
        .read_to_vec()
        .map_err(|error| BundleError::Fetch {
            url: url.to_owned(),
            detail: error.to_string(),
        })
}

/// The path a `file://` URL names, percent-decoded, or `None` for another scheme.
fn file_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path = if let Some(path) = rest.strip_prefix("localhost/") {
        format!("/{path}")
    } else {
        rest.to_owned()
    };
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    Some(PathBuf::from(if cfg!(windows) {
        without_drive_root_slash(&decoded)
    } else {
        &decoded
    }))
}

/// `/D:/dir/file` as a `file:///D:/dir/file` URL decodes it, to the `D:/dir/file` Windows opens;
/// any other path is returned as it is.
fn without_drive_root_slash(path: &str) -> &str {
    match path.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => &path[1..],
        _ => path,
    }
}

impl BundleError {
    /// Turn an I/O failure into a refusal that names the next step (what to run to supply the file),
    /// keeping the action and path in the message.
    fn into_message(self, hint: String) -> Self {
        match self {
            Self::Io { action, path, source } => {
                Self::Refused(format!("{action} {}: {source}; {hint}", path.display()))
            }
            other => other,
        }
    }
}

/// The distinct targets the archives name, for an error that lists them.
fn known_targets(archives: &[Archive]) -> Vec<&str> {
    let mut targets: Vec<&str> = archives.iter().map(|archive| archive.target.as_str()).collect();
    targets.sort_unstable();
    targets.dedup();
    targets
}

#[cfg(test)]
mod tests {
    use super::without_drive_root_slash;

    #[test]
    fn a_windows_file_url_path_loses_its_slash_before_the_drive() {
        assert_eq!(
            without_drive_root_slash("/D:/a/work/v1/x.tar.gz"),
            "D:/a/work/v1/x.tar.gz"
        );
        assert_eq!(without_drive_root_slash("/c:/x"), "c:/x");
    }

    #[test]
    fn any_other_path_is_returned_as_it_is() {
        for path in ["/tmp/x.tar.gz", "/1:/x", "D:/x", "/", ""] {
            assert_eq!(without_drive_root_slash(path), path);
        }
    }
}
