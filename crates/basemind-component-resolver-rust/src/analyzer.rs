//! The seam between the session's budgets and the engine that answers: a [`Loader`] builds an
//! [`Analyzer`] over a Cargo workspace, and the session never names rust-analyzer.

use std::fmt;
use std::path::Path;

use crate::settings::Settings;

/// Why an engine could not load or answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzerError(String);

impl AnalyzerError {
    /// An error carrying `message`, the failed operation and its cause.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for AnalyzerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AnalyzerError {}

/// Where an item is defined: the repository-relative file and the byte span of its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionSpan {
    /// The file that holds the definition.
    pub file: String,
    /// Start byte of the definition's name.
    pub start: u32,
    /// End byte of the definition's name.
    pub end: u32,
}

/// A loaded workspace that answers where a path in a source file is defined.
pub trait Analyzer: Send {
    /// The repository-relative file that defines the item named at byte `offset` of `importer`, or
    /// `None` when the engine resolves it to nothing or to a file outside the repository.
    ///
    /// # Errors
    ///
    /// The engine failed on this one lookup; the session records it as a miss.
    fn definition_file(&mut self, importer: &str, offset: usize) -> Result<Option<String>, AnalyzerError>;

    /// Where the item named at byte `offset` of `file` is defined, as a file and the span of its
    /// name; `None` when the engine resolves it to nothing or to a file outside the repository.
    ///
    /// The default answers `None`: an engine that cannot locate a span yields no definition edges,
    /// and the host keeps its own for the file.
    ///
    /// # Errors
    ///
    /// The engine failed on this one lookup; the session records it as a miss.
    fn definition_span(&mut self, _file: &str, _offset: usize) -> Result<Option<DefinitionSpan>, AnalyzerError> {
        Ok(None)
    }
}

/// Builds an [`Analyzer`] over the Cargo workspace rooted at a directory.
pub trait Loader: Send + Sync + 'static {
    /// Load the workspace under `root`, honouring `settings`.
    ///
    /// # Errors
    ///
    /// The workspace could not be loaded: no manifest, `cargo metadata` failed, or the engine is
    /// not compiled into this build.
    fn load(&self, root: &Path, settings: &Settings) -> Result<Box<dyn Analyzer>, AnalyzerError>;
}

/// The loader of a build without the `code-intel-rust-analyzer` feature: it never loads, so every
/// lookup misses and the host's built-in resolution answers.
#[derive(Debug, Default, Clone, Copy)]
pub struct Unavailable;

impl Loader for Unavailable {
    fn load(&self, _root: &Path, _settings: &Settings) -> Result<Box<dyn Analyzer>, AnalyzerError> {
        Err(AnalyzerError::new(
            "resolver-rust was built without the `code-intel-rust-analyzer` feature",
        ))
    }
}
