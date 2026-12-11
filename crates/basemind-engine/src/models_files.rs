//! The files a model, its tokenizer and the Tesseract trained data occupy on disk, and where each
//! goes: what an offline bundle (`basemind component bundle --with-models`) copies and what
//! `basemind component install --offline --from` puts back.
//!
//! A model is read from the Hugging Face cache layout `<root>/models--<org>--<repo>/snapshots/...`,
//! whose snapshot files are usually symlinks into `blobs/`; the path reported is the one the client
//! reads, so a restored copy is a regular file of the same bytes. The trained data is read from the
//! operator's tessdata directory, or xberg's managed cache when none is configured.

use super::{ModelEntry, ModelError, ModelKind};

/// One file of a cached model, and the path it occupies under the model cache root.
///
/// An offline bundle (`basemind component bundle --with-models`) copies exactly these files and the
/// installer puts them back at [`Self::relative`], so a machine that never reaches the network
/// starts with the same model cache a prefetch would have produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedFile {
    /// The preset name, or the tokenizer's repository.
    pub model: String,
    /// What kind of model the file belongs to.
    pub kind: ModelKind,
    /// Path relative to the model cache root (`models--<org>--<repo>/snapshots/<rev>/<file>`).
    pub relative: std::path::PathBuf,
    /// The file's size in bytes.
    pub size: u64,
}

/// Where the Hugging Face cache this process would use lives: `BASEMIND_MODEL_CACHE_DIR` when set,
/// else `HF_HUB_CACHE`, else `$HF_HOME/hub`. `None` when none of them names one.
#[must_use]
pub fn model_cache_root() -> Option<std::path::PathBuf> {
    if let Some(dir) = crate::config::engine::model_cache_dir() {
        return Some(dir);
    }
    if let Some(dir) = std::env::var_os("HF_HUB_CACHE").filter(|value| !value.is_empty()) {
        return Some(std::path::PathBuf::from(dir));
    }
    std::env::var_os("HF_HOME")
        .filter(|value| !value.is_empty())
        .map(|home| std::path::PathBuf::from(home).join("hub"))
}

/// Every file of `entries` that is already cached under `root`, refusing a model with no cached
/// copy: a bundle that silently left a model out would fail on the machine that took it offline.
///
/// A symlinked snapshot file is reported by the path the Hugging Face client reads, so the installer
/// can reconstruct it as a regular file of the same bytes.
///
/// # Errors
///
/// [`ModelError::Fetch`] naming the model and the cache it is missing from, or the directory that
/// could not be read.
pub fn cached_files(entries: &[ModelEntry], root: &std::path::Path) -> Result<Vec<CachedFile>, ModelError> {
    let mut files = Vec::new();
    for entry in entries {
        let repo = root.join(format!("models--{}", entry.repo.replace('/', "--")));
        let snapshots = repo.join("snapshots");
        if !snapshots.is_dir() {
            return Err(ModelError::Fetch {
                kind: label(entry.kind),
                name: entry.name.clone(),
                reason: format!(
                    "no cached copy of {} under {}; run `basemind models prefetch{}` on a connected machine first",
                    entry.repo,
                    root.display(),
                    prefetch_flag(entry)
                ),
            });
        }
        let mut found = Vec::new();
        walk_files(&snapshots, root, &mut found).map_err(|reason| ModelError::Fetch {
            kind: label(entry.kind),
            name: entry.name.clone(),
            reason,
        })?;
        // `refs/main` is what the client follows to pick a snapshot; carry it beside the files so a
        // restored cache resolves to the snapshot the bundle was built from.
        let reference = repo.join("refs").join("main");
        if reference.is_file() {
            push_file(&reference, root, &mut found).map_err(|reason| ModelError::Fetch {
                kind: label(entry.kind),
                name: entry.name.clone(),
                reason,
            })?;
        }
        if found.is_empty() {
            return Err(ModelError::Fetch {
                kind: label(entry.kind),
                name: entry.name.clone(),
                reason: format!(
                    "{} holds no snapshot files for {}; run `basemind models prefetch{}`",
                    repo.display(),
                    entry.repo,
                    prefetch_flag(entry)
                ),
            });
        }
        for (relative, size) in found {
            files.push(CachedFile {
                model: entry.name.clone(),
                kind: entry.kind,
                relative,
                size,
            });
        }
    }
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(files)
}

/// The `--kind name` a prefetch of `entry` takes, for an error that names the fix.
fn prefetch_flag(entry: &ModelEntry) -> String {
    match entry.kind {
        ModelKind::Embedding => format!(" --embedding {}", entry.name),
        ModelKind::Reranker => format!(" --reranker {}", entry.name),
        ModelKind::Ocr => format!(" --ocr {}", entry.name),
        ModelKind::Tokenizer => " --tokenizer".to_string(),
    }
}

fn label(kind: ModelKind) -> &'static str {
    match kind {
        ModelKind::Embedding => "embedding",
        ModelKind::Reranker => "reranker",
        ModelKind::Tokenizer => "tokenizer",
        ModelKind::Ocr => "OCR language",
    }
}

/// Append every regular file under `dir` that lies below `root`, with its size. A symlink is
/// followed: the Hugging Face cache links a snapshot file to its blob.
fn walk_files(
    dir: &std::path::Path,
    root: &std::path::Path,
    out: &mut Vec<(std::path::PathBuf, u64)>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|error| format!("read {}: {error}", dir.display()))?;
    let mut children: Vec<std::path::PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    children.sort();
    for child in children {
        let metadata = std::fs::metadata(&child).map_err(|error| format!("read {}: {error}", child.display()))?;
        if metadata.is_dir() {
            walk_files(&child, root, out)?;
        } else if metadata.is_file() {
            push_file(&child, root, out)?;
        }
    }
    Ok(())
}

fn push_file(
    path: &std::path::Path,
    root: &std::path::Path,
    out: &mut Vec<(std::path::PathBuf, u64)>,
) -> Result<(), String> {
    let metadata = std::fs::metadata(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| format!("{} is outside the model cache {}", path.display(), root.display()))?;
    out.push((relative.to_path_buf(), metadata.len()));
    Ok(())
}

/// The Tesseract trained data this build pins, as a bundle's `--with-tessdata` resolves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TessdataPin {
    /// The language code, as in `eng`.
    pub language: String,
    /// The pinned SHA-256 of `<language>.traineddata`.
    pub sha256: String,
    /// The pinned size in bytes.
    pub size: u64,
}

/// Every language whose trained data this build pins to a revision, hash and size. Empty in a build
/// without the OCR tier, which downloads no trained data at all.
#[must_use]
pub fn tessdata_pins() -> Vec<TessdataPin> {
    #[cfg(feature = "documents-ocr")]
    {
        crate::extract::doc_tessdata::pinned_languages()
            .map(|pin| TessdataPin {
                language: pin.language.to_owned(),
                sha256: pin.sha256.to_owned(),
                size: pin.size,
            })
            .collect()
    }
    #[cfg(not(feature = "documents-ocr"))]
    {
        Vec::new()
    }
}

/// The directory `--with-tessdata` reads and writes: the operator's `BASEMIND_TESSDATA_DIR`, else
/// xberg's managed trained-data cache, which OCR falls back to. `None` in a build without the OCR
/// tier, where trained data is never loaded.
#[must_use]
pub fn tessdata_dir() -> Option<std::path::PathBuf> {
    #[cfg(feature = "documents-ocr")]
    {
        crate::config::engine::with(|config| config.ocr.tessdata_dir.clone()).or_else(|| {
            Some(
                xberg::ocr::TessdataManager::for_model(None, xberg::core::config::TessdataModel::Fast)
                    .cache_dir()
                    .to_path_buf(),
            )
        })
    }
    #[cfg(not(feature = "documents-ocr"))]
    {
        None
    }
}
