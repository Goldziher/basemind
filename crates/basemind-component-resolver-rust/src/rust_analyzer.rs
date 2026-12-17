//! rust-analyzer behind the [`Loader`] seam (feature `code-intel-rust-analyzer`).
//!
//! The `ra_ap_*` crates are rust-analyzer's own libraries republished weekly with no stability
//! promise, so every use of them stays in this module and every version is pinned exactly in
//! `Cargo.toml`. The workspace is loaded once with its dependencies, the standard library source
//! left out; build scripts and procedural macros run only when the settings ask for them.

use std::path::Path;

use ra_ap_ide::{AnalysisHost, FilePosition, GotoDefinitionConfig, RaFixtureConfig, TextSize};
use ra_ap_load_cargo::{LoadCargoConfig, ProcMacroServerChoice, load_workspace_at};
use ra_ap_project_model::CargoConfig;
use ra_ap_vfs::{Vfs, VfsPath};

use crate::analyzer::{Analyzer, AnalyzerError, DefinitionSpan, Loader};
use crate::settings::Settings;

/// Loads a Cargo workspace into rust-analyzer's analysis host.
#[derive(Debug, Default, Clone, Copy)]
pub struct RustAnalyzerLoader;

impl Loader for RustAnalyzerLoader {
    fn load(&self, root: &Path, settings: &Settings) -> Result<Box<dyn Analyzer>, AnalyzerError> {
        let cargo = CargoConfig::default();
        let load = LoadCargoConfig {
            load_out_dirs_from_check: settings.build_scripts,
            with_proc_macro_server: if settings.proc_macros {
                ProcMacroServerChoice::Sysroot
            } else {
                ProcMacroServerChoice::None
            },
            prefill_caches: false,
            num_worker_threads: 1,
            proc_macro_processes: 1,
        };
        let (database, vfs, _proc_macro_client) = load_workspace_at(root, &cargo, &load, &|_| {}).map_err(|error| {
            AnalyzerError::new(format!("loading the Cargo workspace at {}: {error:#}", root.display()))
        })?;
        // rust-analyzer joins the root onto the working directory without canonicalising it, and the
        // paths its file table returns are spelled that way.
        let root = std::env::current_dir()
            .map_err(|error| AnalyzerError::new(format!("reading the working directory: {error}")))?
            .join(root)
            .to_string_lossy()
            .replace('\\', "/");
        Ok(Box::new(RustAnalyzer {
            host: AnalysisHost::with_database(database),
            vfs,
            root,
        }))
    }
}

struct RustAnalyzer {
    host: AnalysisHost,
    vfs: Vfs,
    /// The canonical repository root, forward-slashed and without a trailing separator.
    root: String,
}

impl RustAnalyzer {
    fn relative(&self, path: &VfsPath) -> Option<String> {
        let path = path.to_string().replace('\\', "/");
        path.strip_prefix(&self.root)
            .map(|rest| rest.trim_start_matches('/').to_owned())
    }
}

impl RustAnalyzer {
    /// The name span of the item named at `offset` of `file`, with its file's repository path, or
    /// `None` when the engine names nothing or a file outside the repository.
    fn target(&self, file: &str, offset: usize) -> Result<Option<DefinitionSpan>, AnalyzerError> {
        let path = VfsPath::new_real_path(format!("{}/{file}", self.root));
        let Some((file_id, excluded)) = self.vfs.file_id(&path) else {
            return Ok(None);
        };
        if matches!(excluded, ra_ap_vfs::FileExcluded::Yes) {
            return Ok(None);
        }
        let offset = TextSize::try_from(offset)
            .map_err(|error| AnalyzerError::new(format!("offset {offset} in {file}: {error}")))?;
        let config = GotoDefinitionConfig {
            ra_fixture: RaFixtureConfig::default(),
        };
        let definitions = self
            .host
            .analysis()
            .goto_definition(FilePosition { file_id, offset }, &config)
            .map_err(|_| AnalyzerError::new(format!("the analysis of {file} was cancelled")))?;
        let Some(target) = definitions.and_then(|found| found.info.into_iter().next()) else {
            return Ok(None);
        };
        let Some(relative) = self.relative(self.vfs.file_path(target.file_id)) else {
            return Ok(None);
        };
        let name = target.focus_range.unwrap_or(target.full_range);
        Ok(Some(DefinitionSpan {
            file: relative,
            start: name.start().into(),
            end: name.end().into(),
        }))
    }
}

impl Analyzer for RustAnalyzer {
    fn definition_file(&mut self, importer: &str, offset: usize) -> Result<Option<String>, AnalyzerError> {
        Ok(self.target(importer, offset)?.map(|span| span.file))
    }

    fn definition_span(&mut self, file: &str, offset: usize) -> Result<Option<DefinitionSpan>, AnalyzerError> {
        self.target(file, offset)
    }
}
