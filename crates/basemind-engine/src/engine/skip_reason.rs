//! Why the scan leaves a file out of the index. A file the code map cannot serve is named by the
//! rule that skipped it, so the caller changes that rule rather than rescanning in a loop.

use std::io::Read;
use std::path::Path;

use crate::config::Config;
use crate::config::rules::expand_pattern;
use crate::lang_rules::Detection;
use crate::path::RelPath;
use crate::scanner_filter::{Filters, IndexFilter};

/// How much of a file is probed for a NUL byte, as the scan does.
const BINARY_PROBE_BYTES: u64 = 8 * 1024;

/// The reason a scan with `config` skips the existing file `rel` under `root`, as a clause that
/// completes "it ...", or `None` when no rule skips it (or the file is not a regular file).
pub(crate) fn skip_reason(root: &Path, config: &Config, rel: &RelPath) -> Option<String> {
    let rel_str = rel.as_str()?;
    let abs = root.join(rel_str);
    if !config.scan.follow_symlinks && has_symlink_component(root, rel_str) {
        return Some("is a symlink (or sits under one) and `scan.follow_symlinks` is off".to_string());
    }
    let meta = std::fs::metadata(&abs).ok().filter(std::fs::Metadata::is_file)?;
    let filter = IndexFilter::new(root, config, crate::retrieval_wiring::backend()).ok()?;
    let filters = filter.filters();
    if let Some(rule) = exclusion(config, filters, rel_str) {
        return Some(rule);
    }
    if filters.listed_kind(rel_str).is_some() {
        return Some("is listed by name but never opened (a lockfile or a `scan.list_only` match)".to_string());
    }
    if !filters.allows(rel_str) {
        return Some("matches no `scan.include` pattern".to_string());
    }
    if let Some(rule) = language_rule(config, filters, &abs, rel_str) {
        return Some(rule);
    }
    if meta.len() > config.scan.max_file_bytes {
        return Some(format!(
            "is {} bytes, over `scan.max_file_bytes` ({})",
            meta.len(),
            config.scan.max_file_bytes
        ));
    }
    if is_binary(&abs) {
        return Some(format!(
            "looks binary (a NUL byte in its first {BINARY_PROBE_BYTES} bytes)"
        ));
    }
    if !filter.is_indexable(&abs) {
        return Some(
            "is ignored by a `.gitignore`, `.ignore`, `.git/info/exclude` or global ignore rule while \
             `scan.respect_gitignore` is on"
                .to_string(),
        );
    }
    None
}

fn has_symlink_component(root: &Path, rel: &str) -> bool {
    let mut current = root.to_path_buf();
    Path::new(rel).components().any(|component| {
        current.push(component.as_os_str());
        std::fs::symlink_metadata(&current).is_ok_and(|meta| meta.file_type().is_symlink())
    })
}

/// The exclude rule that drops `rel`: a `scan.exclude` pattern, an entry of the built-in floor, or a
/// skipped submodule.
fn exclusion(config: &Config, filters: &Filters, rel: &str) -> Option<String> {
    if !filters.excluded(rel) {
        return None;
    }
    let matching = |pattern: &str| globset::Glob::new(pattern).is_ok_and(|glob| glob.compile_matcher().is_match(rel));
    if let Some(pattern) = config
        .scan
        .exclude
        .iter()
        .find(|pattern| expand_pattern(pattern).iter().any(|glob| matching(glob)))
    {
        return Some(format!("matches the `scan.exclude` pattern `{pattern}`"));
    }
    if let Some(pattern) = crate::scanner_filter::floor_entries().find(|pattern| matching(pattern)) {
        return Some(format!(
            "matches the built-in exclude `{pattern}` (`scan.floor_allow` re-includes it)"
        ));
    }
    Some("is inside a submodule that `scan.skip_submodules` skips".to_string())
}

/// Why no grammar takes `rel`, unless it is a document the document lane indexes.
fn language_rule(config: &Config, filters: &Filters, abs: &Path, rel: &str) -> Option<String> {
    match filters.detect_lang(rel) {
        Detection::Lang(_) => None,
        Detection::Disabled => Some("is in a language that `[languages]` disables".to_string()),
        Detection::Unknown if is_indexed_document(config, filters, abs, rel) => None,
        Detection::Unknown => Some("is in a language with no supported grammar".to_string()),
    }
}

/// Whether the document lane extracts `rel`: the lane is built in, its scope allows the path and
/// its format is one the lane reads.
#[cfg(all(feature = "documents", feature = "intelligence"))]
fn is_indexed_document(config: &Config, filters: &Filters, abs: &Path, rel: &str) -> bool {
    filters.doc_allowed(rel) && crate::scanner_docs::should_extract_document_as(abs, &config.documents, None).is_some()
}

/// The same question for the component lane, which admits a format its helper may cover.
#[cfg(all(feature = "documents", not(feature = "intelligence")))]
fn is_indexed_document(config: &Config, filters: &Filters, abs: &Path, rel: &str) -> bool {
    filters.doc_allowed(rel)
        && crate::scanner_docs_admission::should_extract_document_unstacked(abs, &config.documents, None, true)
            .is_some()
}

#[cfg(not(feature = "documents"))]
fn is_indexed_document(_config: &Config, _filters: &Filters, _abs: &Path, _rel: &str) -> bool {
    false
}

fn is_binary(abs: &Path) -> bool {
    let mut probe = Vec::new();
    std::fs::File::open(abs)
        .and_then(|file| file.take(BINARY_PROBE_BYTES).read_to_end(&mut probe))
        .is_ok_and(|_| crate::scanner::looks_binary(&probe))
}

#[cfg(test)]
#[path = "skip_reason_tests.rs"]
mod tests;
