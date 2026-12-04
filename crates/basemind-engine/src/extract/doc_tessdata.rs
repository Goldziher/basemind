//! Operator-supplied Tesseract trained data (`tessdata_dir`).
//!
//! xberg looks for `<lang>.traineddata` in its own search chain and downloads a missing file from
//! the `main` branch of `tessdata_fast`. With a directory configured, OCR is pointed at it, and a
//! directory that lacks a file turns OCR off instead of falling through to that download.

use std::path::{Path, PathBuf};

use xberg::core::config::OcrConfig;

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
            None => Self::Supplied(Box::new(config)),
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
