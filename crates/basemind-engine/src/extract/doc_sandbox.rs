//! Per-platform sandboxes for the isolated extraction worker (issue #722).
//!
//! `[documents] isolate = "process"` contains a parser's crash. This module also contains what a
//! parser can do if it is exploited: the worker confines itself, before it reads a document, to
//! reading a small fixed set of system paths and reading and writing its own scratch directory, with
//! no network and no new process. The pieces:
//!
//! - [`super::doc_sandbox_policy`]: the policy table, one row per path and capability, no system
//!   calls, tested on every host;
//! - [`super::doc_sandbox_filters`]: the seccomp program and the Seatbelt profile built from a policy,
//!   also tested on every host;
//! - `doc_sandbox_linux`, `doc_sandbox_macos`, `doc_sandbox_windows`: the system calls, one per
//!   operating system, each behind `cfg`.
//!
//! This module picks the platform's layers, reports which ones took hold, and applies the operator's
//! choice ([`DocSandbox`]): `auto` runs with whatever the platform offers and records a notice for
//! every layer it lacks, `require` makes the worker refuse documents unless every layer is in place,
//! `off` skips the sandbox. The scanning process stages each document into the worker's scratch
//! directory ([`stage_input`]), because a pooled worker serves many documents and a sandbox cannot be
//! widened after it is applied.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::doc_record::FileMapDoc;
use super::doc_sandbox_policy::{Host, SandboxPolicy, SandboxSpec};
use crate::config::engine::DocSandbox;

/// Directory of the scratch area that holds the staged document.
const INPUT_DIR: &str = "input";

/// Which layers a worker applied and which it could not, reported to the scanning process in the
/// worker's first frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Enforcement {
    /// The layers in force, named for the log and `index_status`.
    pub enforced: Vec<String>,
    /// One sentence for each layer that is not in force and what that leaves open.
    pub notices: Vec<String>,
}

impl Enforcement {
    /// Whether every layer the platform is meant to have is in force.
    pub(crate) fn is_complete(&self) -> bool {
        self.notices.is_empty()
    }
}

/// Whether this build has a sandbox implementation at all.
pub(crate) fn is_available() -> bool {
    Host::CURRENT.is_supported()
}

/// Sandbox this process as `spec` says. `Err` is a refusal under `require`: the worker must not
/// parse anything. Under `auto` a missing layer is a notice in the returned [`Enforcement`].
pub(crate) fn apply(spec: &SandboxSpec) -> Result<Enforcement, String> {
    if spec.mode == DocSandbox::Off {
        return Ok(Enforcement::default());
    }
    judge(spec.mode, apply_for_host(&SandboxPolicy::for_host(Host::CURRENT, spec)))
}

/// What `mode` makes of the layers that took hold: under `require`, a missing one is a refusal.
fn judge(mode: DocSandbox, enforcement: Enforcement) -> Result<Enforcement, String> {
    if mode == DocSandbox::Require && !enforcement.is_complete() {
        return Err(format!(
            "[documents] worker_sandbox = \"require\" but the sandbox is incomplete: {}",
            enforcement.notices.join("; ")
        ));
    }
    Ok(enforcement)
}

#[cfg(target_os = "linux")]
fn apply_for_host(policy: &SandboxPolicy) -> Enforcement {
    super::doc_sandbox_linux::apply(policy)
}

#[cfg(target_os = "macos")]
fn apply_for_host(policy: &SandboxPolicy) -> Enforcement {
    super::doc_sandbox_macos::apply(policy)
}

#[cfg(windows)]
fn apply_for_host(policy: &SandboxPolicy) -> Enforcement {
    super::doc_sandbox_windows::apply(policy)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn apply_for_host(_policy: &SandboxPolicy) -> Enforcement {
    Enforcement {
        enforced: Vec::new(),
        notices: vec!["this platform has no worker sandbox; the worker runs with the user's privileges".to_string()],
    }
}

/// Make `scratch` writable by a sandboxed worker. Only Windows needs it (a Low integrity process
/// writes only to Low-labelled locations); elsewhere the directory's ordinary permissions suffice.
#[cfg(windows)]
pub(crate) fn prepare_scratch(scratch: &Path) -> io::Result<()> {
    super::doc_sandbox_windows::prepare_scratch(scratch)
}

#[cfg(not(windows))]
pub(crate) fn prepare_scratch(_scratch: &Path) -> io::Result<()> {
    Ok(())
}

/// The sandbox choice a pool carries: what the operator asked for, and the directories every worker
/// may read besides its scratch directory.
#[derive(Debug, Clone)]
pub(crate) struct SandboxSetting {
    mode: DocSandbox,
    read_roots: Vec<PathBuf>,
}

impl Default for SandboxSetting {
    /// No sandbox: what a pool built without a setting does.
    fn default() -> Self {
        Self {
            mode: DocSandbox::Off,
            read_roots: Vec::new(),
        }
    }
}

impl SandboxSetting {
    /// `mode`, with the worker `program`'s directory (a library loaded after start is found there)
    /// and the operator's tessdata directory as the extra read roots.
    pub(crate) fn new(mode: DocSandbox, program: &Path, tessdata_dir: Option<PathBuf>) -> Self {
        let read_roots = program
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .into_iter()
            .chain(tessdata_dir)
            .collect();
        Self { mode, read_roots }
    }

    /// Whether workers sandbox themselves here, so documents are staged into their scratch directory.
    fn is_active(&self) -> bool {
        self.mode != DocSandbox::Off && is_available()
    }

    /// The spec for a worker about to start, and the scratch directory it owns when it has one. The
    /// directory is removed when the worker is dropped.
    pub(crate) fn spec_for_new_worker(&self) -> io::Result<(SandboxSpec, Option<tempfile::TempDir>)> {
        let mut spec = SandboxSpec {
            mode: self.mode,
            scratch: PathBuf::new(),
            read_roots: self.read_roots.clone(),
        };
        if !self.is_active() {
            return Ok((spec, None));
        }
        let scratch = tempfile::Builder::new().prefix("basemind-doc-worker-").tempdir()?;
        prepare_scratch(scratch.path())?;
        spec.scratch = scratch.path().to_path_buf();
        Ok((spec, Some(scratch)))
    }

    /// Stage `source` for a worker with `spec`, or `None` when workers are not sandboxed and read it
    /// where it is.
    pub(crate) fn stage(&self, spec: &SandboxSpec, source: &Path) -> io::Result<Option<StagedInput>> {
        if !self.is_active() {
            return Ok(None);
        }
        stage_input(&spec.scratch, source).map(Some)
    }
}

/// Record what a worker reported about its sandbox: one warning per process for an incomplete one,
/// so a scan of thousands of documents says it once.
pub(crate) fn note_sandbox(enforcement: &Enforcement) {
    static NOTICE: Once = Once::new();
    if enforcement.is_complete() {
        tracing::debug!(layers = ?enforcement.enforced, "document extraction worker sandbox applied");
        return;
    }
    NOTICE.call_once(|| {
        tracing::warn!(
            enforced = ?enforcement.enforced,
            notices = ?enforcement.notices,
            "the document extraction worker sandbox is incomplete; set [documents] worker_sandbox = \"require\" to refuse documents instead"
        );
    });
}

/// A document staged in a worker's scratch directory. Removing it on drop keeps the scratch
/// directory from filling across the documents one worker serves.
#[derive(Debug)]
pub(crate) struct StagedInput {
    path: PathBuf,
}

impl StagedInput {
    /// Where the worker reads the document.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Put `source` back where the extractor recorded the staged copy's path (xberg's
    /// `source_uri` and `final_uri` metadata, a warning naming the file), so a sandboxed extraction
    /// records what an unsandboxed one does and no scratch path outlives its worker.
    pub(crate) fn unstage(&self, source: &Path, doc: &mut FileMapDoc) {
        let staged = self.path.to_string_lossy();
        let original = source.to_string_lossy();
        let escaped = |text: &str| serde_json::to_string(text).map(|quoted| quoted[1..quoted.len() - 1].to_owned());
        let pairs = std::iter::once((staged.to_string(), original.to_string()))
            .chain(escaped(&staged).ok().zip(escaped(&original).ok()))
            .collect::<Vec<_>>();
        let restore = |text: &mut String| {
            for (from, to) in &pairs {
                if text.contains(from.as_str()) {
                    *text = text.replace(from.as_str(), to);
                }
            }
        };
        doc.metadata.iter_mut().for_each(|(_, value)| restore(value));
        doc.processing_warnings.iter_mut().for_each(restore);
    }
}

impl Drop for StagedInput {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Put `source` in `scratch`, under its own file name (the extractor reads the name and extension)
/// in a directory of its own, so a worker returned to the pool never loses a later document's copy
/// to an earlier one's cleanup. A hard link when the filesystem allows it, else a copy: either way
/// the worker never needs a path outside its scratch directory.
pub(crate) fn stage_input(scratch: &Path, source: &Path) -> io::Result<StagedInput> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the document has no file name"))?;
    let dir = scratch
        .join(INPUT_DIR)
        .join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
    std::fs::create_dir_all(&dir)?;
    let staged = StagedInput { path: dir.join(name) };
    if std::fs::hard_link(source, &staged.path).is_err() {
        std::fs::copy(source, &staged.path)?;
    }
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(mode: DocSandbox, scratch: &Path) -> SandboxSpec {
        SandboxSpec {
            mode,
            scratch: scratch.to_path_buf(),
            read_roots: Vec::new(),
        }
    }

    #[test]
    fn off_applies_nothing_and_reports_nothing() {
        let enforcement = apply(&spec(DocSandbox::Off, Path::new("/nonexistent"))).expect("off never refuses");
        assert_eq!(enforcement, Enforcement::default());
    }

    #[test]
    fn a_staged_document_keeps_its_name_and_content_and_is_removed_on_drop() {
        let source_dir = tempfile::tempdir().expect("source dir");
        let scratch = tempfile::tempdir().expect("scratch");
        let source = source_dir.path().join("report.pdf");
        std::fs::write(&source, b"%PDF-1.7").expect("write");

        let staged = stage_input(scratch.path(), &source).expect("stage");
        assert_eq!(staged.path().file_name(), source.file_name());
        assert!(staged.path().starts_with(scratch.path().join(INPUT_DIR)));
        assert_eq!(std::fs::read(staged.path()).expect("read staged"), b"%PDF-1.7");
        let staged_path = staged.path().to_path_buf();
        drop(staged);
        assert!(!staged_path.exists(), "the staged copy is removed");
        assert!(!staged_path.parent().expect("dir").exists(), "and so is its directory");
        assert!(source.exists(), "the original is untouched");
    }

    #[test]
    fn unstaging_records_the_source_path_where_the_extractor_named_the_staged_copy() {
        let source_dir = tempfile::tempdir().expect("source dir");
        let scratch = tempfile::tempdir().expect("scratch");
        let source = source_dir.path().join("guide.md");
        std::fs::write(&source, "# Guide\n").expect("write");
        let staged = stage_input(scratch.path(), &source).expect("stage");
        let staged_path = staged.path().to_string_lossy().into_owned();
        let source_path = source.to_string_lossy().into_owned();
        let additional = |path: &str| {
            serde_json::json!({"final_uri": path, "source_kind": "uri", "source_uri": path}).to_string()
        };
        let mut doc = FileMapDoc {
            schema_ver: crate::extract::SCHEMA_VER,
            mime_type: "text/markdown".to_owned(),
            content: "# Guide\n".to_owned(),
            metadata: vec![
                ("title".to_owned(), "Guide".to_owned()),
                ("additional".to_owned(), additional(&staged_path)),
            ],
            detected_languages: Vec::new(),
            chunks: Vec::new(),
            embedding_model: String::new(),
            embedding_dim: 0,
            keywords: Vec::new(),
            entities: Vec::new(),
            summary: None,
            language_confidences: Vec::new(),
            config_digest: String::new(),
            linear_chunked: false,
            text_fallback: false,
            embed_failed: false,
            processing_warnings: vec![format!("markdown: could not read {staged_path}")],
        };

        staged.unstage(&source, &mut doc);

        assert_eq!(
            doc.metadata,
            vec![
                ("title".to_owned(), "Guide".to_owned()),
                ("additional".to_owned(), additional(&source_path)),
            ]
        );
        assert_eq!(
            doc.processing_warnings,
            vec![format!("markdown: could not read {source_path}")]
        );
    }

    #[test]
    fn two_documents_of_the_same_name_are_staged_side_by_side() {
        let source_dir = tempfile::tempdir().expect("source dir");
        let scratch = tempfile::tempdir().expect("scratch");
        let first = source_dir.path().join("a").join("doc.txt");
        let second = source_dir.path().join("b").join("doc.txt");
        for (path, text) in [(&first, "one"), (&second, "two")] {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        }
        let staged_first = stage_input(scratch.path(), &first).expect("stage first");
        let staged_second = stage_input(scratch.path(), &second).expect("stage second");
        assert_ne!(staged_first.path(), staged_second.path());
        assert_eq!(std::fs::read_to_string(staged_first.path()).expect("read"), "one");
        assert_eq!(std::fs::read_to_string(staged_second.path()).expect("read"), "two");
        drop(staged_first);
        assert!(staged_second.path().exists(), "dropping one leaves the other");
    }

    #[test]
    fn a_path_without_a_file_name_cannot_be_staged() {
        let scratch = tempfile::tempdir().expect("scratch");
        let error = stage_input(scratch.path(), Path::new("/")).expect_err("no file name");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_missing_source_is_an_error_not_an_empty_staged_file() {
        let scratch = tempfile::tempdir().expect("scratch");
        let error = stage_input(scratch.path(), &scratch.path().join("absent.pdf")).expect_err("missing");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn an_inactive_setting_stages_nothing_and_owns_no_scratch_directory() {
        let setting = SandboxSetting::new(DocSandbox::Off, Path::new("/opt/bin/basemind"), None);
        let (spec, scratch) = setting.spec_for_new_worker().expect("spec");
        assert!(scratch.is_none());
        assert_eq!(spec.mode, DocSandbox::Off);
        assert!(setting.stage(&spec, Path::new("/x/a.pdf")).expect("stage").is_none());
    }

    #[test]
    fn the_read_roots_are_the_programs_directory_and_the_tessdata_directory() {
        let setting = SandboxSetting::new(
            DocSandbox::Auto,
            Path::new("/opt/bin/basemind"),
            Some(PathBuf::from("/srv/tessdata")),
        );
        assert_eq!(
            setting.read_roots,
            [PathBuf::from("/opt/bin"), PathBuf::from("/srv/tessdata")]
        );
        let bare = SandboxSetting::new(DocSandbox::Auto, Path::new("basemind"), None);
        assert!(
            bare.read_roots.is_empty(),
            "a bare program name has no directory to grant"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn an_active_setting_gives_each_worker_its_own_scratch_directory() {
        let setting = SandboxSetting::new(DocSandbox::Auto, Path::new("/opt/bin/basemind"), None);
        let (first, first_dir) = setting.spec_for_new_worker().expect("first");
        let (second, _second_dir) = setting.spec_for_new_worker().expect("second");
        let first_dir = first_dir.expect("an active setting owns a scratch directory");
        assert_eq!(first.scratch, first_dir.path());
        assert_ne!(first.scratch, second.scratch);
        let source_dir = tempfile::tempdir().expect("source dir");
        let source = source_dir.path().join("a.md");
        std::fs::write(&source, "# a").expect("write");
        let staged = setting.stage(&first, &source).expect("stage").expect("staged");
        assert!(staged.path().starts_with(&first.scratch));
    }

    #[test]
    fn require_refuses_an_incomplete_sandbox_and_auto_accepts_it() {
        let incomplete = Enforcement {
            enforced: vec!["seccomp".to_string()],
            notices: vec!["Landlock is unavailable".to_string()],
        };
        let refusal = judge(DocSandbox::Require, incomplete.clone()).expect_err("require refuses");
        assert!(refusal.contains("Landlock is unavailable"), "{refusal}");
        assert_eq!(judge(DocSandbox::Auto, incomplete.clone()), Ok(incomplete));
        assert!(judge(DocSandbox::Require, Enforcement::default()).is_ok());
    }
}
