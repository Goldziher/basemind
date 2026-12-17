//! What an indexer needs before its command can run (issues #813, #816).
//!
//! `scip-clang` reads a compilation database, which the build system writes and basemind does not
//! guess at: [`compdb`] finds one, or names the one command that would write it, or says what to do.
//! `scip-ruby` takes the files to type-check from `sorbet/config`, or from a path argument when the
//! project has none: [`ruby_args`] picks the command shape. [`setup_notes`] turns both into `doctor`
//! lines. Nothing here reads the environment (the caller passes the `PATH` directories); only
//! [`generate_compdb`] spawns a process, and it runs a configure step, never a build.

use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use super::run::{IndexerCommand, RunError, run_indexer};
use super::toolchain::find_on_path;

/// The compilation database's file name.
pub const COMPDB: &str = "compile_commands.json";
/// Where a CMake configure step with `-B build` writes it.
const BUILD_COMPDB: &str = "build/compile_commands.json";
const CMAKE_LISTS: &str = "CMakeLists.txt";
const BUILD_DIR: &str = "build";
const SORBET_CONFIG: &str = "sorbet/config";
const COMPDB_FLAG: &str = "--compdb-path=";
/// The size cap for a generated compilation database, in bytes.
const COMPDB_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// The CMake configure step that writes a compilation database into `build/`.
const CMAKE_ARGS: [&str; 4] = ["-S", ".", "-B", BUILD_DIR];
const CMAKE_EXPORT: &str = "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON";

/// Where a compilation database for `scip-clang` stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compdb {
    /// A database exists, at this repository-relative path.
    Present(String),
    /// None exists, but `CMakeLists.txt` and `cmake` are there: [`generate_compdb`] can write one.
    Generatable,
    /// None exists and none can be made without the build command; the text says what to do.
    Missing(String),
}

/// Failure to produce a compilation database.
#[derive(Debug, Error)]
pub enum CompdbError {
    #[error("{0}")]
    Missing(String),
    #[error("could not create {path}: {source}")]
    BuildDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("`cmake` did not write compile_commands.json: {0}")]
    Configure(#[source] RunError),
}

fn has_compdb(root: &Path, rel: &str) -> bool {
    root.join(rel).is_file()
}

fn missing_text(path_dirs: &[PathBuf]) -> String {
    let bear = if find_on_path("bear", path_dirs).is_some() {
        "`bear` is on PATH"
    } else {
        "`bear` is not on PATH"
    };
    format!(
        "no {COMPDB}; scip-clang needs one. With CMake run `cmake -S . -B build -DCMAKE_EXPORT_COMPILE_COMMANDS=ON`; \
         for Make or another build system record one with `bear -- <your build command>` ({bear}), or name the \
         file with `--compdb-path=<path>` in the entry's `command` and `args`"
    )
}

/// The state of the compilation database for the repository at `root`.
pub fn compdb(root: &Path, path_dirs: &[PathBuf]) -> Compdb {
    if has_compdb(root, COMPDB) {
        return Compdb::Present(COMPDB.to_string());
    }
    if has_compdb(root, BUILD_COMPDB) {
        return Compdb::Present(BUILD_COMPDB.to_string());
    }
    if root.join(CMAKE_LISTS).is_file() && find_on_path("cmake", path_dirs).is_some() {
        return Compdb::Generatable;
    }
    Compdb::Missing(missing_text(path_dirs))
}

/// The `scip-clang` arguments for `root`: the database at the root, or the one CMake left in `build/`.
pub fn clang_args(root: &Path) -> Vec<String> {
    let rel = if !has_compdb(root, COMPDB) && has_compdb(root, BUILD_COMPDB) {
        BUILD_COMPDB
    } else {
        COMPDB
    };
    vec![format!("{COMPDB_FLAG}{rel}")]
}

/// Whether `args` are the ones [`clang_args`] produces, so a command the operator wrote is left alone.
pub fn is_preset_clang_args(args: &[String]) -> bool {
    matches!(args, [only] if [COMPDB, BUILD_COMPDB].iter().any(|rel| *only == format!("{COMPDB_FLAG}{rel}")))
}

/// Write the compilation database with a CMake configure step (no build) and return its
/// repository-relative path. A database that already exists is returned as it is.
pub fn generate_compdb(root: &Path, path_dirs: &[PathBuf], timeout: Duration) -> Result<String, CompdbError> {
    match compdb(root, path_dirs) {
        Compdb::Present(rel) => Ok(rel),
        Compdb::Missing(text) => Err(CompdbError::Missing(text)),
        Compdb::Generatable => {
            let build = root.join(BUILD_DIR);
            std::fs::create_dir_all(&build).map_err(|source| CompdbError::BuildDir {
                path: build.clone(),
                source,
            })?;
            let mut args: Vec<String> = CMAKE_ARGS.iter().map(ToString::to_string).collect();
            args.push(CMAKE_EXPORT.to_string());
            let command = IndexerCommand {
                program: find_on_path("cmake", path_dirs)
                    .map_or_else(|| "cmake".to_string(), |found| found.display().to_string()),
                args,
                output: root.join(BUILD_COMPDB),
                directory: false,
                max_bytes: COMPDB_MAX_BYTES,
                timeout,
            };
            run_indexer(root, &command, &build.join("cmake.basemind.log")).map_err(CompdbError::Configure)?;
            Ok(BUILD_COMPDB.to_string())
        }
    }
}

/// The `scip-ruby` arguments for `root`. With `sorbet/config` the indexer type-checks what the config
/// lists; without one it is given the repository root as its input path.
pub fn ruby_args(root: &Path) -> Vec<String> {
    let mut args = vec!["--index-file".to_string(), "index.scip".to_string()];
    if !root.join(SORBET_CONFIG).is_file() {
        args.push(".".to_string());
    }
    args
}

/// `doctor` lines for the families whose indexer needs more than a binary: what is missing and the fix.
/// Empty for a repository that is neither C or C++ with CMake or a database, nor Ruby.
pub fn setup_notes(root: &Path, path_dirs: &[PathBuf]) -> Vec<String> {
    let mut notes = Vec::new();
    if has_compdb(root, COMPDB) || has_compdb(root, BUILD_COMPDB) || root.join(CMAKE_LISTS).is_file() {
        match compdb(root, path_dirs) {
            Compdb::Present(_) => {}
            Compdb::Generatable => notes.push(format!(
                "clang: no {COMPDB}; `scan --external-indexes` writes build/{COMPDB} with `cmake -S . -B build \
                 -DCMAKE_EXPORT_COMPILE_COMMANDS=ON`"
            )),
            Compdb::Missing(text) => notes.push(format!("clang: {text}")),
        }
    }
    if root.join("Gemfile").is_file() && !root.join(SORBET_CONFIG).is_file() {
        notes.push(
            "ruby: no sorbet/config; scip-ruby is given `.` as its input. Add sorbet/config (`--dir=.`, with \
             `--ignore=` for vendored code) to choose the files; install scip-ruby from its release or with \
             `gem install scip-ruby`"
                .to_string(),
        );
    }
    notes
}

#[cfg(test)]
#[path = "prepare_tests.rs"]
mod tests;
