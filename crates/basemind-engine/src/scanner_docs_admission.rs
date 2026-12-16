//! Which files the document tier admits, without the tier.
//!
//! The extension and MIME tables, the archive / binary / unsafe-format guards, the settled-entry
//! test and the type of the text formats a documents component answers are pure: they decide whether
//! a non-source file is a document and whether a tracked document still needs work. They live
//! outside the `documents` feature so the ungated component lane
//! ([`crate::scanner_docs_component`]) admits exactly the files the xberg lane does (ADR-0064,
//! #855).
//!
//! Two facts the lanes do not share are parameters. **OCR availability** is the compiled OCR tier
//! for the xberg lane and a possibly-covering installed component for the ungated one. **MIME
//! detection** is xberg's own detector (extension table, then `mime_guess`) for the xberg lane, and
//! [`document_mime`] here for a build that links no detector at all.

use std::path::Path;
use std::sync::OnceLock;

use ahash::AHashSet;

use crate::config::DocumentsConfig;

/// Archive / compressed-container extensions. ALWAYS rejected: xberg's archive extractor is not
/// compiled in (recursively unpacking and embedding every entry was the observed 1119%-CPU / 15 GB
/// footgun), and `documents.extract_archives` is accepted but inert. This extension floor is the
/// primary guard because MIME detection is extension-based and several of these
/// (`.jar/.whl/.war/...`) collapse to `application/octet-stream` via the `mime_guess` fallback, so a
/// MIME-only denylist would miss them.
const ARCHIVE_EXTENSIONS: &[&str] = &[
    "zip", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "zstd", "7z", "rar", "lz", "lz4", "lzma", "br",
    "cab", "ar", "iso", "dmg", "jar", "war", "ear", "apk", "whl", "egg", "deb", "rpm", "nupkg", "pkg", "msi", "crate",
];

/// Native / compiled-binary extensions. ALWAYS rejected — these carry no extractable text.
const BINARY_EXTENSIONS: &[&str] = &[
    "so", "dylib", "dll", "a", "o", "obj", "bin", "exe", "wasm", "class", "pyc", "pyo", "pyd", "node", "pack", "idx",
];

/// Document formats temporarily rejected because xberg 1.0.14 routes them through biblib 0.4.3's
/// vulnerable quick-xml 0.37 parser (RUSTSEC-2026-0194). Remove with the matching MIME guard once
/// xberg #1398 ships its already-landed biblib 0.8 / quick-xml 0.41 dependency update.
const UNSAFE_DOCUMENT_EXTENSIONS: &[&str] = &["enw"];

/// MIME counterpart to [`UNSAFE_DOCUMENT_EXTENSIONS`]. Keeping both guards makes the rejection
/// explicit even if extension-based MIME detection learns another EndNote XML suffix.
const UNSAFE_DOCUMENT_MIME: &[&str] = &["application/x-endnote+xml"];

/// Archive MIME denylist (belt-and-suspenders with [`ARCHIVE_EXTENSIONS`]) — catches content-typed
/// archives that map to a real archive MIME. Entries ending in `/` are prefix matches (see
/// [`matches_mime`]).
const ARCHIVE_MIME: &[&str] = &[
    "application/zip",
    "application/x-tar",
    "application/gzip",
    "application/x-7z-compressed",
    "application/java-archive",
    "application/vnd.rar",
];

/// Binary MIME denylist — the unambiguously non-extractable native-binary + audio/video/font
/// families. ALWAYS rejected. `image/` is deliberately NOT listed here: with the OCR tier compiled
/// in, xberg extracts text from images. Without it they are denied separately, see
/// [`is_denied_binary_or_archive`].
const BINARY_MIME: &[&str] = &[
    "application/wasm",
    "application/x-executable",
    "application/x-sharedlib",
    "application/x-mach-binary",
    "application/octet-stream",
    "audio/",
    "video/",
    "font/",
];

/// The MIME type a build without the document stack reports for an extension: the formats a
/// `documents` component answers (`basemind_component_documents::covers`) that a file name alone
/// identifies. A build that links no detector has only this table, so a format missing from it is
/// never offered to the helper and its content is never indexed: PDF, email, HTML and the Office
/// and OpenDocument families were missing once, which left `docs_search` with no hit for them.
/// The values are the ones the xberg detector reports for the same extensions — the table is
/// compared against it in this module's tests — so the ungated lane and the xberg lane
/// store the same `mime_type` for the same file. A format this table does not name has no type in
/// this build, and therefore no extraction.
const UNSTACKED_MIME: &[(&str, &str)] = &[
    ("md", "text/markdown"),
    ("markdown", "text/markdown"),
    ("txt", "text/plain"),
    ("ipynb", "application/x-ipynb+json"),
    ("pdf", "application/pdf"),
    ("eml", "message/rfc822"),
    ("html", "text/html"),
    ("htm", "text/html"),
    ("csv", "text/csv"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("odp", "application/vnd.oasis.opendocument.presentation"),
    ("rtf", "application/rtf"),
];

/// The type [`UNSTACKED_MIME`] names for `path`'s extension.
pub(crate) fn document_mime(path: &Path) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    UNSTACKED_MIME
        .iter()
        .find(|(name, _)| *name == extension)
        .map(|(_, mime)| (*mime).to_string())
}

/// Whether this build links the OCR tier.
pub(crate) const fn ocr_compiled() -> bool {
    cfg!(feature = "documents-ocr")
}

/// True for a MIME type whose only text comes from OCR: every raster image. SVG is XML and is read
/// as text.
pub(crate) fn is_ocr_only_mime(mime_type: &str) -> bool {
    mime_type.starts_with("image/") && mime_type != "image/svg+xml"
}

/// Lazily-initialized `AHashSet` view of `exts`, built once and reused across all scanner threads.
///
/// Replaces the O(n) `slice::contains` call in [`is_denied_binary_or_archive`] with an O(1) hash
/// lookup. The `OnceLock` ensures thread-safe initialisation.
fn ext_set(
    cell: &'static OnceLock<AHashSet<&'static str>>,
    exts: &'static [&'static str],
) -> &'static AHashSet<&'static str> {
    cell.get_or_init(|| exts.iter().copied().collect())
}

fn archive_ext_set() -> &'static AHashSet<&'static str> {
    static SET: OnceLock<AHashSet<&'static str>> = OnceLock::new();
    ext_set(&SET, ARCHIVE_EXTENSIONS)
}

fn binary_ext_set() -> &'static AHashSet<&'static str> {
    static SET: OnceLock<AHashSet<&'static str>> = OnceLock::new();
    ext_set(&SET, BINARY_EXTENSIONS)
}

/// True when a file must be skipped by the document tier because it is unsafe to parse, a binary
/// blob, an archive / compressed container, on the user-configured `extension_denylist`, or a raster
/// image unless `[documents.ocr] enabled` is on and `ocr_available` says something can read an image
/// (it would be indexed with metadata and no text).
pub(crate) fn is_denied_binary_or_archive(
    abs: &Path,
    mime_type: &str,
    cfg: &DocumentsConfig,
    ocr_available: bool,
) -> bool {
    if let Some(ext) = abs.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if UNSAFE_DOCUMENT_EXTENSIONS.contains(&ext_lower.as_str())
            || binary_ext_set().contains(ext_lower.as_str())
            || cfg
                .extension_denylist
                .iter()
                .any(|e| crate::config::rules::normalize_extension(e) == ext_lower)
        {
            return true;
        }
        if archive_ext_set().contains(ext_lower.as_str()) {
            return true;
        }
    }
    if BINARY_MIME.iter().any(|entry| matches_mime(entry, mime_type)) {
        return true;
    }
    if UNSAFE_DOCUMENT_MIME.iter().any(|entry| matches_mime(entry, mime_type)) {
        return true;
    }
    if ARCHIVE_MIME.iter().any(|entry| matches_mime(entry, mime_type)) {
        return true;
    }
    !(cfg.ocr.enabled && ocr_available) && is_ocr_only_mime(mime_type)
}

/// The admission gate both document lanes run. Returns the MIME type when the file should be
/// document-extracted, or `None` when it should be skipped (configured-off, archive/binary, MIME
/// unknown, MIME outside the allowlist). The type is `given` when the caller knows it (a
/// dependency's extension-less `README`), else `detect` answers it.
///
/// `ocr_available` is whether this build can read a raster image, and `detect` is the MIME detector
/// of the lane asking: the two facts a `slim` build cannot share with an xberg one.
///
/// The MIME allowlist is treated as "match this exact MIME OR a prefix ending in `/`" so callers can
/// say `"image/"` to whitelist every image type.
pub(crate) fn should_extract_document_with(
    abs: &Path,
    cfg: &DocumentsConfig,
    given: Option<&str>,
    ocr_available: bool,
    detect: impl Fn(&Path) -> Option<String>,
) -> Option<String> {
    if !cfg.enabled {
        return None;
    }
    let mime_type = match given {
        Some(mime_type) => mime_type.to_string(),
        None => detect(abs)?,
    };
    if is_denied_binary_or_archive(abs, &mime_type, cfg, ocr_available) {
        return None;
    }
    if cfg.mime_allowlist.is_empty() {
        return Some(mime_type);
    }
    let allowed = cfg.mime_allowlist.iter().any(|entry| matches_mime(entry, &mime_type));
    if allowed { Some(mime_type) } else { None }
}

/// [`should_extract_document_with`] for a build that links no MIME detector: the type comes from
/// [`document_mime`], and OCR is available only when the compiled OCR tier is.
pub(crate) fn should_extract_document_unstacked(
    abs: &Path,
    cfg: &DocumentsConfig,
    given: Option<&str>,
    ocr_available: bool,
) -> Option<String> {
    should_extract_document_with(abs, cfg, given, ocr_available || ocr_compiled(), document_mime)
}

pub(crate) fn matches_mime(entry: &str, mime_type: &str) -> bool {
    if entry == mime_type {
        return true;
    }
    if let Some(prefix) = entry.strip_suffix('/') {
        return mime_type.starts_with(prefix) && mime_type.as_bytes().get(prefix.len()) == Some(&b'/');
    }
    false
}

/// The pure (IO-free) half of the `process_doc` unchanged fast path: does a tracked entry settle the
/// current pass without re-processing? True when the content hash and preset both match AND either
/// the doc is embedded, a prior pass already attempted embedding (issue #44 follow-up — a failed
/// attempt must not be re-extracted + retried every scan), or this pass does not ask to embed. The
/// caller ANDs this with a blob-existence probe (the blob may have been GC'd out from under a
/// still-tracked entry).
///
/// The entry must also carry the current `config_digest` (so a changed chunk / extraction knob
/// re-processes the doc), and `reflush` (the embed policy changed since the last scan) sends every
/// doc that wants vectors back through the pipeline so its rows are rebuilt from the cached blob.
pub(crate) fn doc_entry_settled(
    existing: &crate::store::DocEntry,
    hash_hex: &str,
    embedding_preset: &str,
    embed_requested: bool,
    config_digest: &str,
    reflush: bool,
) -> bool {
    existing.hash_hex == hash_hex
        && existing.embedding_preset == embedding_preset
        && existing.config_digest == config_digest
        && !(embed_requested && reflush)
        && (existing.embedded || existing.embed_attempted || !embed_requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unstacked_detector_names_the_text_formats_a_component_answers() {
        assert_eq!(document_mime(Path::new("guide.md")).as_deref(), Some("text/markdown"));
        assert_eq!(document_mime(Path::new("notes.txt")).as_deref(), Some("text/plain"));
        assert_eq!(
            document_mime(Path::new("analysis.ipynb")).as_deref(),
            Some("application/x-ipynb+json")
        );
        assert_eq!(document_mime(Path::new("README")), None);
        assert_eq!(document_mime(Path::new("archive.zip")), None);
    }

    /// A file the helper can read must be offered to it: before the table named PDF and email, a
    /// build with a `documents` component skipped both and `docs_search` never found their text.
    #[test]
    fn the_unstacked_detector_names_the_binary_and_markup_formats_a_component_covers() {
        for (name, mime) in [
            ("bridge-report.pdf", "application/pdf"),
            ("archive-notice.eml", "message/rfc822"),
            ("observatory.html", "text/html"),
            ("OBSERVATORY.HTM", "text/html"),
            ("table.csv", "text/csv"),
            (
                "club-handbook.docx",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            ),
            ("minutes.odt", "application/vnd.oasis.opendocument.text"),
        ] {
            assert_eq!(document_mime(Path::new(name)).as_deref(), Some(mime), "{name}");
            assert_eq!(
                should_extract_document_unstacked(Path::new(name), &DocumentsConfig::default(), None, true).as_deref(),
                Some(mime),
                "{name} is admitted to the component lane"
            );
        }
    }

    /// Every type the table reports is the one the xberg detector reports.
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    #[test]
    fn every_unstacked_type_is_the_one_the_xberg_detector_reports() {
        for (extension, mime) in UNSTACKED_MIME {
            let name = format!("sample.{extension}");
            assert_eq!(
                crate::scanner_docs::detect_document_mime(Path::new(&name)).as_deref(),
                Some(*mime),
                "{name}: the table and the xberg detector disagree"
            );
        }
    }

    #[test]
    fn a_denied_extension_is_never_a_document() {
        let cfg = DocumentsConfig::default();
        for name in ["archive.zip", "lib.dylib", "notes.enw", "payload.bin"] {
            assert_eq!(
                should_extract_document_unstacked(Path::new(name), &cfg, Some("text/plain"), true),
                None,
                "{name} must be rejected by the extension floor"
            );
        }
    }

    #[test]
    fn a_raster_image_is_admitted_only_when_ocr_is_on_and_available() {
        let image = Path::new("scan.png");
        let off = DocumentsConfig::default();
        assert_eq!(
            should_extract_document_with(image, &off, Some("image/png"), true, document_mime),
            None,
            "OCR is off by default"
        );
        let on = DocumentsConfig {
            ocr: crate::config::OcrConfig {
                enabled: true,
                ..off.ocr.clone()
            },
            ..off
        };
        assert_eq!(
            should_extract_document_with(image, &on, Some("image/png"), false, document_mime),
            None,
            "nothing in this build can read the image"
        );
        assert_eq!(
            should_extract_document_with(image, &on, Some("image/png"), true, document_mime).as_deref(),
            Some("image/png")
        );
    }

    #[test]
    fn the_mime_allowlist_matches_prefixes_and_exact_types() {
        let cfg = DocumentsConfig {
            mime_allowlist: vec!["text/".to_string()],
            ..DocumentsConfig::default()
        };
        assert_eq!(
            should_extract_document_unstacked(Path::new("notes.txt"), &cfg, None, true).as_deref(),
            Some("text/plain")
        );
        assert_eq!(
            should_extract_document_unstacked(Path::new("guide.md"), &cfg, None, true).as_deref(),
            Some("text/markdown")
        );
        let exact = DocumentsConfig {
            mime_allowlist: vec!["application/pdf".to_string()],
            ..DocumentsConfig::default()
        };
        assert_eq!(
            should_extract_document_unstacked(Path::new("notes.txt"), &exact, None, true),
            None
        );
    }
}
