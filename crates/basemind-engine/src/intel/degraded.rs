//! Files whose precise resolution engine gave up, summarised for the answers that depend on the
//! resolution facts.
//!
//! The resolve pass records, per file, the engine that produced its facts and why a precise engine
//! gave up ([`crate::intel::model::FileResolvedRefs::degraded_reason`]). A reader cannot tell "this
//! name is ambiguous" from "the resolver gave up on this file" without that reason, so every surface
//! over the facts reports it: the graph commands' shared coverage, `code_refs` callers and
//! implementations, `index_status`, and the scan summary.
//!
//! One summary is computed per scan (`sweep`) and carried in the status sidecar, so a read answers
//! it without reopening every resolution blob: the counts are per reason, and the first few paths
//! (in path order) show which files to look at.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::path::RelPath;
use crate::store::Store;

/// How many degraded files an answer names. The count stays exact; only the path list is capped.
pub const EXAMPLE_FILES: usize = 3;

/// One file whose precise resolver gave up, with the reason it recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DegradedFile {
    /// Repository-relative path.
    pub path: RelPath,
    /// `timeout`, `node_cap`, `non_utf8`, `error` or `unsupported`.
    pub reason: String,
    /// The specific cause behind `reason` when the engine reported one (`step_cap`, `syntax_error`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// One bounded line behind `cause`: the budget counters or the first syntax error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Files whose precise resolution engine gave up, per reason, with the first few paths.
///
/// Absent from an answer when nothing degraded, so a healthy repository keeps its previous shape.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DegradedResolution {
    /// Files the precise engine gave up on.
    pub files: usize,
    /// How many of them gave up for each reason (`node_cap`, `timeout`, …).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_reason: BTreeMap<String, usize>,
    /// How many of them gave up for each specific cause the engine reported (`step_cap`,
    /// `syntax_error`, `other`, …); a file whose engine named none is not counted here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_cause: BTreeMap<String, usize>,
    /// The first [`EXAMPLE_FILES`] in path order, so a reader knows where to look.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<DegradedFile>,
    /// A component the stitch asked first and fell back from, with the host's reason and the
    /// install command. Absent when no component was involved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
}

impl DegradedResolution {
    /// One-line note for a `resolution_note` or a scan summary:
    /// `resolution degraded for 3 files: node_cap 2, timeout 1 (first: a.py (node_cap), ...)`.
    pub fn note(&self) -> String {
        let files = self.files_note();
        match (&self.component, files) {
            (Some(component), Some(files)) => format!("{component}; {files}"),
            (Some(component), None) => component.clone(),
            (None, Some(files)) => files,
            (None, None) => String::new(),
        }
    }

    /// The per-file half of [`Self::note`], or `None` when no file degraded.
    fn files_note(&self) -> Option<String> {
        if self.files == 0 {
            return None;
        }
        let plural = if self.files == 1 { "" } else { "s" };
        let reasons = self
            .by_reason
            .iter()
            .chain(&self.by_cause)
            .map(|(reason, count)| format!("{reason} {count}"))
            .collect::<Vec<_>>()
            .join(", ");
        if self.examples.is_empty() {
            return Some(format!(
                "resolution degraded for {} file{plural}: {reasons}",
                self.files
            ));
        }
        let examples = self
            .examples
            .iter()
            .map(|file| match (&file.cause, &file.detail) {
                (Some(cause), Some(detail)) => format!("{} ({}: {cause}; {detail})", file.path, file.reason),
                (Some(cause), None) => format!("{} ({}: {cause})", file.path, file.reason),
                _ => format!("{} ({})", file.path, file.reason),
            })
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "resolution degraded for {} file{plural}: {reasons} (first: {examples})",
            self.files
        ))
    }

    /// A summary carrying only a component fallback: the stitch asked a helper and used the engine
    /// compiled into the core instead.
    #[must_use]
    pub fn component(reason: impl Into<String>) -> Self {
        Self {
            component: Some(reason.into()),
            ..Self::default()
        }
    }

    /// Summarise `files` (path and reason, `reason:cause` when the engine named a cause) into the bounded answer: the exact count, the count per
    /// reason, and the first [`EXAMPLE_FILES`] paths in path order, so the answer is deterministic
    /// whatever order the scan visited the files in. `None` when no file degraded.
    pub(crate) fn from_files(files: Vec<(RelPath, String)>) -> Option<Self> {
        if files.is_empty() {
            return None;
        }
        let mut files = files;
        files.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        let count = files.len();
        let mut by_reason: BTreeMap<String, usize> = BTreeMap::new();
        let mut by_cause: BTreeMap<String, usize> = BTreeMap::new();
        for (_, recorded) in &files {
            let (reason, cause, _) = split_recorded(recorded);
            *by_reason.entry(reason.to_owned()).or_default() += 1;
            if let Some(cause) = cause {
                *by_cause.entry(cause.to_owned()).or_default() += 1;
            }
        }
        let examples = files
            .into_iter()
            .take(EXAMPLE_FILES)
            .map(|(path, recorded)| {
                let (reason, cause, detail) = split_recorded(&recorded);
                DegradedFile {
                    path,
                    reason: reason.to_owned(),
                    cause: cause.map(str::to_owned),
                    detail: detail.map(str::to_owned),
                }
            })
            .collect();
        Some(Self {
            files: count,
            by_reason,
            by_cause,
            examples,
            component: None,
        })
    }
}

/// The recorded form of a file's degradation: the reason, then `:` and the cause when there is one,
/// then a newline and the detail line when there is one.
fn recorded(facts: &crate::intel::model::FileResolvedRefs) -> Option<String> {
    let reason = facts.degraded_reason?.as_str();
    let mut recorded = match &facts.degraded_cause {
        Some(cause) => format!("{reason}:{cause}"),
        None => reason.to_owned(),
    };
    if let Some(detail) = facts.degraded_detail.as_deref().filter(|detail| !detail.is_empty()) {
        recorded.push('\n');
        recorded.push_str(detail);
    }
    Some(recorded)
}

/// Split a [`recorded`] value into the reason, the optional cause and the optional detail.
fn split_recorded(recorded: &str) -> (&str, Option<&str>, Option<&str>) {
    let (head, detail) = match recorded.split_once('\n') {
        Some((head, detail)) => (head, Some(detail)),
        None => (recorded, None),
    };
    match head.split_once(':') {
        Some((reason, cause)) => (reason, Some(cause), detail),
        None => (head, None, detail),
    }
}

/// Fold a component fallback into a pass's summary. `None` in, `None` out when the component did
/// not record a failure; a component-only pass yields a summary with no files degraded.
#[must_use]
pub(crate) fn merge_component(
    summary: Option<DegradedResolution>,
    reason: Option<String>,
) -> Option<DegradedResolution> {
    match (summary, reason) {
        (None, Some(reason)) => Some(DegradedResolution::component(reason)),
        (Some(mut summary), Some(reason)) => {
            summary.component = Some(reason);
            Some(summary)
        }
        (summary, None) => summary,
    }
}

/// The degraded-resolution summary the last scan recorded, or `None` when it recorded none or this
/// index predates the field.
pub fn from_store(store: &Store) -> Option<DegradedResolution> {
    crate::store::read_status_sidecar(&store.basemind_dir)?.resolution_degraded
}

/// Where the per-path half of the summary lives: the reasons a scoped pass merges rather than
/// re-deriving by reopening every resolution blob. Absent on an index written before this file
/// existed, which sends the first scoped pass through a full [`sweep`].
const FILES_FILE: &str = "resolution-degraded.msgpack";

fn files_path(store: &Store) -> PathBuf {
    // Inside the view, like the file map it describes: a wipe of the view takes it along instead
    // of leaving reasons for a corpus that no longer exists.
    store.view_dir.join(FILES_FILE)
}

fn read_files(store: &Store) -> Option<BTreeMap<RelPath, String>> {
    let bytes = std::fs::read(files_path(store)).ok()?;
    rmp_serde::from_slice(&bytes).ok()
}

/// Replace the recorded map with `files`. The old map goes first: a write that then fails leaves no
/// map, so the next scoped or skipped pass falls back to a full [`sweep`] instead of reusing reasons
/// of files that have stopped degrading.
fn write_files(store: &Store, files: &BTreeMap<RelPath, String>) {
    let path = files_path(store);
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "degraded resolution map: could not drop the previous map");
    }
    let Ok(bytes) = rmp_serde::to_vec(files) else {
        return;
    };
    if let Err(error) = crate::store_blob::write_bytes_atomic(path, &bytes) {
        tracing::warn!(%error, "degraded resolution map: could not record it; the next pass recomputes");
    }
}

/// Read every indexed file's resolution facts and summarise the files a precise engine gave up on.
/// `None` when none degraded. Files of a language with no resolver carry no facts to blame.
///
/// Runs once at the end of a full scan, never on a read path: the status sidecar then answers every
/// reader. A blob that cannot be read is skipped, like the resolver's own best-effort contract.
pub fn sweep(store: &Store) -> Option<DegradedResolution> {
    let mut degraded: BTreeMap<RelPath, String> = BTreeMap::new();
    let mut supported: ahash::AHashMap<&str, bool> = ahash::AHashMap::new();
    for (path, entry) in &store.index.files {
        let language = entry.language.as_str();
        let supported = *supported
            .entry(language)
            .or_insert_with(|| crate::intel::resolve::supports(language));
        if !supported {
            continue;
        }
        let Ok(Some(facts)) = store.read_resolved_by_hex(&entry.hash_hex) else {
            continue;
        };
        let Some(recorded) = recorded(&facts) else {
            continue;
        };
        degraded.insert(path.clone(), recorded);
    }
    write_files(store, &degraded);
    DegradedResolution::from_files(degraded.into_iter().collect())
}

/// [`sweep`] for a scoped pass: reload the reasons of the files the pass did not touch and read only
/// `paths` (the changed, removed and probed ones), so the cost follows the pass rather than the
/// corpus. Falls back to a full [`sweep`] when no map was recorded yet.
pub fn sweep_paths(store: &Store, paths: &[String]) -> Option<DegradedResolution> {
    let Some(mut files) = read_files(store) else {
        return sweep(store);
    };
    let mut supported: ahash::AHashMap<String, bool> = ahash::AHashMap::new();
    for path in paths {
        let rel = RelPath::from(path.as_str());
        files.remove(&rel);
        let Some(entry) = store.index.files.get(&rel) else {
            continue;
        };
        let language = entry.language.as_str();
        let supported = *supported
            .entry(language.to_string())
            .or_insert_with(|| crate::intel::resolve::supports(language));
        if !supported {
            continue;
        }
        let Ok(Some(facts)) = store.read_resolved_by_hex(&entry.hash_hex) else {
            continue;
        };
        if let Some(recorded) = recorded(&facts) {
            files.insert(rel, recorded);
        }
    }
    // A file the index no longer holds cannot be degraded: drop an entry a full scan that never
    // finished its resolve left behind.
    files.retain(|path, _| store.index.files.contains_key(path));
    write_files(store, &files);
    DegradedResolution::from_files(files.into_iter().collect())
}

/// Python source just over the stack-graph size cap, so the precise engine gives up with
/// `node_cap` and the locals fallback answers. It defines `big`, so a pinned callers answer has a
/// definition to grade. Shared by the scan, impact and status tests.
#[cfg(all(test, feature = "code-intel-stack"))]
pub(crate) fn over_cap_python() -> String {
    let mut body = String::from("def big():\n    return 1\n");
    while body.len() <= crate::intel::stackgraph::MAX_STACKGRAPH_BYTES {
        body.push_str("# padding for the stack-graph size cap\n");
    }
    body
}

#[cfg(test)]
#[path = "degraded_tests.rs"]
mod tests;
