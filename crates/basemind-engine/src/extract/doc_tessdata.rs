//! Operator-supplied Tesseract trained data (`tessdata_dir`).
//!
//! xberg looks for `<lang>.traineddata` in its own search chain and downloads a missing file from
//! the `main` branch of `tessdata_fast`. With a directory configured, OCR is pointed at it, and a
//! directory that lacks a file turns OCR off instead of falling through to that download.
//!
//! A file in the directory is hashed against the pin this build records for the same language (the
//! revision, SHA-256 and byte size `ATTRIBUTIONS.md` lists). A file that differs is reported once,
//! naming both hashes, and still used: an operator may supply other trained data on purpose, and
//! `BASEMIND_TESSDATA_DIR` is an operator-only choice (a repository's `basemind.toml` cannot set
//! it). `basemind models prefetch --ocr` is the path that replaces a wrong file with the pin.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use xberg::core::config::OcrConfig;

/// The `tesseract-ocr/tessdata_fast` commit the pins below and `ATTRIBUTIONS.md` name.
#[cfg(feature = "documents-ocr")]
pub(crate) const TESSDATA_FAST_REVISION: &str = "87416418657359cb625c412a48b6e1d6d41c29bd";

/// One `<language>.traineddata` pinned to a source revision, SHA-256 and byte size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pin<'a> {
    pub(crate) language: &'a str,
    pub(crate) sha256: &'a str,
    pub(crate) size: u64,
}

/// Only `eng` is pinned: it is the only trained-data file whose revision, SHA-256 and size this
/// repository's `ATTRIBUTIONS.md` records. A language is added here only after its pin is listed
/// there, never copied from a dependency.
pub(crate) const PINNED: &[Pin<'static>] = &[Pin {
    language: "eng",
    sha256: "7d4322bd2a7749724879683fc3912cb542f19906c83bcc1a52132556427170b2",
    size: 4_113_088,
}];

/// The pin for `language`, when this build pins it.
#[cfg(feature = "documents-ocr")]
pub(crate) fn pin(language: &str) -> Option<&'static Pin<'static>> {
    PINNED.iter().find(|pin| pin.language == language)
}

/// Every pinned language, in table order.
#[cfg(feature = "documents-ocr")]
pub(crate) fn pinned_languages() -> impl Iterator<Item = &'static Pin<'static>> {
    PINNED.iter()
}

/// A trained-data file whose hash is not the pinned one.
#[derive(Debug, PartialEq, Eq)]
struct Mismatch {
    file: PathBuf,
    expected: String,
    actual: String,
}

/// What a hashed file looked like when it was read, so a replaced file is hashed again.
type Stamp = (u64, Option<SystemTime>);

/// What an operator-supplied tessdata directory means for one extraction.
#[derive(Debug)]
pub(crate) enum Tessdata {
    /// No directory configured: xberg resolves and downloads as it always did.
    Unset,
    /// OCR reads this directory and nothing else.
    Supplied(Box<OcrConfig>),
    /// The directory lacks this file: OCR is unavailable and the rest of the document tier runs.
    Missing(PathBuf),
}

impl Tessdata {
    /// The configured directory (`None` when unset) checked for the trained data of OCR's
    /// languages.
    pub(crate) fn resolve(dir: Option<&Path>) -> Self {
        let Some(dir) = dir else {
            return Self::Unset;
        };
        let config = OcrConfig {
            tessdata_path: Some(dir.to_path_buf()),
            ..OcrConfig::default()
        };
        match missing_file(dir, &config.language) {
            Some(file) => Self::Missing(file),
            None => {
                warn_on_mismatch(dir, &config.language);
                Self::Supplied(Box::new(config))
            }
        }
    }

    /// The OCR block to hand xberg; `None` unless a usable directory is configured.
    pub(crate) fn into_ocr(self) -> Option<OcrConfig> {
        match self {
            Self::Supplied(config) => Some(*config),
            Self::Unset | Self::Missing(_) => None,
        }
    }

    /// Whether OCR must be switched off. A [`Self::Missing`] file is reported once.
    pub(crate) fn disables_ocr(&self) -> bool {
        let Self::Missing(file) = self else {
            return false;
        };
        crate::config::trust::warn_once(format!(
            "OCR is unavailable: the tessdata directory holds no {}; copy the file there (the rest of the \
             document tier is unaffected)",
            file.display()
        ));
        true
    }
}

/// `digest` marked when this build OCRs but the configured tessdata directory lacks a trained-data
/// file. A document extracted then carries no OCR text, and installing the file leaves its content
/// hash unchanged, so the mark makes the digest differ and the document is extracted again.
pub(crate) fn mark_digest(digest: String) -> String {
    let dir = crate::config::engine::with(|config| config.ocr.tessdata_dir.clone());
    mark_digest_for(digest, super::doc_tiers::ocr_compiled(), dir.as_deref())
}

fn mark_digest_for(digest: String, ocr_compiled: bool, dir: Option<&Path>) -> String {
    if ocr_compiled && matches!(Tessdata::resolve(dir), Tessdata::Missing(_)) {
        format!("{digest}/tessdata-missing")
    } else {
        digest
    }
}

/// Report once each pinned file of `dir` that differs from its pin.
fn warn_on_mismatch(dir: &Path, languages: &[String]) {
    for mismatch in mismatches(dir, languages, PINNED) {
        crate::config::trust::warn_once(format!(
            "{} has SHA-256 {}, not the {} that basemind pins for it (tessdata_fast); OCR reads it as \
             supplied, so check it is the model you meant. To install the pin, run `basemind models \
             prefetch --ocr` with this directory as BASEMIND_TESSDATA_DIR; a file that is not the pin is \
             moved aside",
            mismatch.file.display(),
            mismatch.actual,
            mismatch.expected,
        ));
    }
}

/// The files `<language>.traineddata` under `dir` that `pins` lists and whose hash differs. A file
/// that cannot be read is not reported: OCR reports it when it loads the file.
fn mismatches<'a>(dir: &Path, languages: &[String], pins: &[Pin<'a>]) -> Vec<Mismatch> {
    languages
        .iter()
        .filter_map(|language| {
            let pin = pins.iter().find(|pin| pin.language == language)?;
            let file = dir.join(format!("{language}.traineddata"));
            let actual = file_sha256(&file)?;
            (actual != pin.sha256).then(|| Mismatch {
                file,
                expected: pin.sha256.to_string(),
                actual,
            })
        })
        .collect()
}

/// The lowercase hex SHA-256 of `file`, reused while its size and modification time are unchanged:
/// OCR resolves the directory for every document.
fn file_sha256(file: &Path) -> Option<String> {
    static HASHED: OnceLock<Mutex<HashMap<PathBuf, (Stamp, String)>>> = OnceLock::new();
    let meta = std::fs::metadata(file).ok()?;
    let stamp = (meta.len(), meta.modified().ok());
    let mut hashed = HASHED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some((seen, hash)) = hashed.get(file)
        && *seen == stamp
    {
        return Some(hash.clone());
    }
    let bytes = std::fs::read(file).ok()?;
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    hashed.insert(file.to_path_buf(), (stamp, hash.clone()));
    Some(hash)
}

/// The first `<language>.traineddata` under `dir` that is not a file.
fn missing_file(dir: &Path, languages: &[String]) -> Option<PathBuf> {
    languages
        .iter()
        .map(|language| dir.join(format!("{language}.traineddata")))
        .find(|file| !file.is_file())
}

#[cfg(test)]
#[path = "doc_tessdata_tests.rs"]
mod tests;
