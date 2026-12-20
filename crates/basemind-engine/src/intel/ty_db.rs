//! The ty database the Python name engine resolves through (feature `code-intel-ty`): an in-memory
//! file system holding one module, ty's vendored typeshed and fixed program settings.
//!
//! The database is built once per resolve worker and reused: [`TyDb::load_module`] overwrites the
//! module's bytes and syncs the path, so salsa drops what it cached for the previous file.

use std::sync::Arc;

use ruff_db::diagnostic::Diagnostic;
use ruff_db::files::{File, Files, system_path_to_file};
use ruff_db::system::{InMemorySystem, MemoryFileSystem, System, SystemPath, SystemPathBuf};
use ruff_db::vendored::VendoredFileSystem;
use ty_module_resolver::{FallibleStrategy, SearchPathSettings};
use ty_python_core::ProgramFile;
use ty_python_core::program::{Program, ProgramSettings};
use ty_python_semantic::dependency::DependencyMetadata;
use ty_python_semantic::lint::{LintRegistry, RuleSelection};
use ty_python_semantic::{AnalysisSettings, PythonVersionWithSource, default_lint_registry};

/// The virtual directory the one module lives in, also the only search root.
const ROOT: &str = "/";

/// The virtual path of the module being resolved.
const MODULE: &str = "/module.py";

/// Test hooks that make the database's failure arms reachable. Each flag is thread-local and
/// one-shot: the next call on the same thread consumes it, so parallel tests do not see each other's.
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::Cell;

    thread_local! {
        /// The next [`super::TyDb::new`] returns `None`, as when ty rejects the search paths.
        pub(crate) static FAIL_NEW: Cell<bool> = const { Cell::new(false) };
        /// The next [`super::TyDb::load_module`] returns `None`, as when the module cannot be written or read.
        pub(crate) static FAIL_LOAD: Cell<bool> = const { Cell::new(false) };
        /// The next query on a pooled database panics inside ty's call.
        pub(crate) static PANIC_IN_QUERY: Cell<bool> = const { Cell::new(false) };
        /// How many leased databases were dropped without being given back on this thread.
        pub(crate) static DISCARDED: Cell<usize> = const { Cell::new(0) };
    }
}

/// One worker's database.
#[salsa::db]
#[derive(Clone)]
pub(crate) struct TyDb {
    storage: salsa::Storage<Self>,
    files: Arc<Files>,
    system: InMemorySystem,
    memory: MemoryFileSystem,
    vendored: &'static VendoredFileSystem,
    program_settings: ProgramSettings,
    rule_selection: Arc<RuleSelection>,
    analysis_settings: Arc<AnalysisSettings>,
    module: SystemPathBuf,
    /// Whether the module has been read once, so later writes must sync the path.
    loaded: bool,
}

impl TyDb {
    /// A database over an empty file system and the vendored typeshed. `None` when ty rejects the
    /// search paths.
    pub(crate) fn new() -> Option<Self> {
        #[cfg(test)]
        if seam::FAIL_NEW.replace(false) {
            return None;
        }
        let memory = MemoryFileSystem::with_current_directory(ROOT);
        let vendored = ty_vendored::file_system();
        let system = InMemorySystem::from_memory_fs(memory.clone());
        let mut program_settings = ProgramSettings::empty(vendored);
        program_settings.search_paths = SearchPathSettings::new(vec![SystemPathBuf::from(ROOT)])
            .to_search_paths(&system, vendored, &FallibleStrategy)
            .ok()?;
        let db = Self {
            storage: salsa::Storage::default(),
            files: Arc::default(),
            system,
            memory,
            vendored,
            program_settings,
            rule_selection: Arc::new(RuleSelection::from_registry(default_lint_registry())),
            analysis_settings: Arc::new(AnalysisSettings::default()),
            module: SystemPath::new(MODULE).to_path_buf(),
            loaded: false,
        };
        db.program_settings.search_paths.try_register_static_roots(&db);
        Some(db)
    }

    /// Make `text` the module's content and return its file. The previous content, and everything
    /// salsa derived from it, is dropped.
    pub(crate) fn load_module(&mut self, text: &str) -> Option<File> {
        #[cfg(test)]
        if seam::FAIL_LOAD.replace(false) {
            return None;
        }
        self.memory.write_file_all(&self.module, text).ok()?;
        if self.loaded {
            let module = self.module.clone();
            File::sync_path(self, &module);
        }
        let file = system_path_to_file(self, &self.module).ok()?;
        self.loaded = true;
        Some(file)
    }
}

#[salsa::db]
impl ruff_db::Db for TyDb {
    fn vendored(&self) -> &VendoredFileSystem {
        self.vendored
    }

    fn system(&self) -> &dyn System {
        &self.system
    }

    fn files(&self) -> &Files {
        &self.files
    }
}

#[salsa::db]
impl ty_module_resolver::Db for TyDb {}

#[salsa::db]
impl ty_python_core::Db for TyDb {
    fn should_check_file(&self, file: File) -> bool {
        !file.path(self).is_vendored_path()
    }
}

#[salsa::db]
impl ty_python_semantic::Db for TyDb {
    fn check_file(&self, _file: File) -> Vec<Diagnostic> {
        Vec::new()
    }

    fn program_file(&self, file: File) -> ProgramFile<'_> {
        Program::from_settings(self, &self.program_settings).program_file(self, file)
    }

    fn python_version_with_source(&self, _file: File) -> &PythonVersionWithSource {
        &self.program_settings.python_version
    }

    fn rule_selection(&self, _file: File) -> &RuleSelection {
        &self.rule_selection
    }

    fn lint_registry(&self) -> &LintRegistry {
        default_lint_registry()
    }

    fn analysis_settings(&self, _file: File) -> &AnalysisSettings {
        &self.analysis_settings
    }

    fn project_root(&self, _file: File) -> &SystemPath {
        SystemPath::new(ROOT)
    }

    fn dependency_metadata(&self, _file: File) -> Option<&DependencyMetadata> {
        None
    }

    fn verbose(&self) -> bool {
        false
    }

    fn is_open_file(&self, _file: File) -> bool {
        false
    }

    fn dyn_clone(&self) -> Box<dyn ty_python_semantic::Db> {
        Box::new(self.clone())
    }
}

#[salsa::db]
impl salsa::Database for TyDb {}
