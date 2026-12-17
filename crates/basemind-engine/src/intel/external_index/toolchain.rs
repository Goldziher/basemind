//! Toolchain detection for external indexers (issue #809).
//!
//! One row per indexer family: the indexer binary and how to ask it for its version, the build inputs
//! that say the repository is one of that family, and the command that would produce an index. The
//! report is read-only. It looks for the binary in the `PATH` directories the caller passes (this
//! layer reads no environment variable) and for build inputs in the repository; it never spawns a
//! build, and runs a binary only for `--version` when the caller asks for versions.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long an indexer may take to print its version.
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const VERSION_POLL: Duration = Duration::from_millis(20);

/// The argument of a family's `invocation` that [`Family::command`] replaces with the project name.
pub const PROJECT_PLACEHOLDER: &str = "{project}";

/// One indexer family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Family {
    /// Short name shown in `basemind doctor`.
    pub name: &'static str,
    /// Languages (the names `basemind lang` prints) the indexer covers.
    pub languages: &'static [&'static str],
    /// The indexer binary looked up on `PATH`.
    pub binary: &'static str,
    /// Arguments that make the binary print its version.
    pub version_args: &'static [&'static str],
    /// Files or directories whose presence marks the repository as this family. A name with a leading
    /// `*.` is an extension match in the repository root.
    pub build_inputs: &'static [&'static str],
    /// The command that would produce an index, as the user would run it.
    pub index_command: &'static str,
    /// The same command as a program and its arguments, run directly and never through a shell.
    /// [`PROJECT_PLACEHOLDER`] stands for the project name the caller supplies.
    pub invocation: &'static [&'static str],
    /// Binaries other than the indexer that producing an index needs (a toolchain or runtime), looked
    /// up on `PATH`.
    pub prerequisites: &'static [&'static str],
    /// Where that command writes its index, relative to the repository root.
    pub output: &'static str,
}

/// The SCIP indexer families the integrations (#812-#820) target. Each carries only what detection
/// needs; the per-language integrations pin tested indexer versions.
pub const FAMILIES: &[Family] = &[
    Family {
        name: "go",
        languages: &["go"],
        binary: "scip-go",
        version_args: &["--version"],
        build_inputs: &["go.mod"],
        index_command: "scip-go --output index.scip",
        prerequisites: &["go"],
        invocation: &["scip-go", "--output", "index.scip"],
        output: "index.scip",
    },
    Family {
        name: "typescript",
        languages: &["typescript", "javascript", "tsx"],
        binary: "scip-typescript",
        version_args: &["--version"],
        build_inputs: &["tsconfig.json", "package.json"],
        index_command: "scip-typescript index",
        prerequisites: &["node"],
        invocation: &["scip-typescript", "index"],
        output: "index.scip",
    },
    Family {
        name: "python",
        languages: &["python"],
        binary: "scip-python",
        version_args: &["--version"],
        build_inputs: &["pyproject.toml", "setup.py", "requirements.txt"],
        index_command: "scip-python index . --project-name <name>",
        prerequisites: &["node"],
        invocation: &["scip-python", "index", ".", "--project-name", PROJECT_PLACEHOLDER],
        output: "index.scip",
    },
    Family {
        name: "java",
        languages: &["java", "kotlin", "scala"],
        binary: "scip-java",
        version_args: &["--version"],
        build_inputs: &["pom.xml", "build.gradle", "build.gradle.kts", "build.sbt"],
        index_command: "scip-java index",
        prerequisites: &["java"],
        invocation: &["scip-java", "index"],
        output: "index.scip",
    },
    Family {
        name: "clang",
        languages: &["c", "cpp"],
        binary: "scip-clang",
        version_args: &["--version"],
        build_inputs: &["compile_commands.json", "CMakeLists.txt"],
        index_command: "scip-clang --compdb-path=compile_commands.json",
        prerequisites: &[],
        invocation: &["scip-clang", "--compdb-path=compile_commands.json"],
        output: "index.scip",
    },
    Family {
        name: "dotnet",
        languages: &["csharp"],
        binary: "scip-dotnet",
        version_args: &["--version"],
        build_inputs: &["*.sln", "*.csproj"],
        index_command: "scip-dotnet index",
        prerequisites: &["dotnet"],
        invocation: &["scip-dotnet", "index"],
        output: "index.scip",
    },
    Family {
        name: "ruby",
        languages: &["ruby"],
        binary: "scip-ruby",
        version_args: &["--version"],
        build_inputs: &["Gemfile", "sorbet/config"],
        index_command: "scip-ruby --index-file index.scip",
        prerequisites: &[],
        invocation: &["scip-ruby", "--index-file", "index.scip"],
        output: "index.scip",
    },
    Family {
        name: "dart",
        languages: &["dart"],
        binary: "scip_dart",
        version_args: &["--version"],
        build_inputs: &["pubspec.yaml"],
        index_command: "dart pub global run scip_dart .",
        prerequisites: &["dart"],
        invocation: &["dart", "pub", "global", "run", "scip_dart", "."],
        output: "index.scip",
    },
    Family {
        name: "haskell",
        languages: &["haskell"],
        binary: "hiedb",
        version_args: &["--version"],
        build_inputs: &["*.cabal", "stack.yaml"],
        index_command: "hiedb -D .hiedb index .hie",
        prerequisites: &["ghc"],
        invocation: &["hiedb", "-D", ".hiedb", "index", ".hie"],
        output: ".hiedb",
    },
    Family {
        name: "swift",
        languages: &["swift"],
        binary: "swift",
        version_args: &["--version"],
        build_inputs: &["Package.swift", "*.xcodeproj"],
        index_command: "swift build -Xswiftc -index-store-path -Xswiftc .build/default/index/store",
        prerequisites: &[],
        invocation: &[
            "swift",
            "build",
            "-Xswiftc",
            "-index-store-path",
            "-Xswiftc",
            ".build/default/index/store",
        ],
        output: ".build/default/index/store",
    },
];

impl Family {
    /// The program and arguments that produce an index, with the project name filled in.
    pub fn command(&self, project: &str) -> (String, Vec<String>) {
        let mut parts = self
            .invocation
            .iter()
            .map(|part| if *part == PROJECT_PLACEHOLDER { project } else { *part }.to_string());
        let program = parts.next().unwrap_or_default();
        (program, parts.collect())
    }
}

/// What detection found for one family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FamilyReport {
    pub family: &'static Family,
    /// The indexer binary, when found in a `PATH` directory.
    pub binary_path: Option<PathBuf>,
    /// Its version line, when versions were requested and the binary answered in time.
    pub version: Option<String>,
    /// The build inputs present in the repository, as the table names them.
    pub build_inputs_present: Vec<&'static str>,
    /// The prerequisites ([`Family::prerequisites`]) not found on `PATH`.
    pub missing_prerequisites: Vec<&'static str>,
}

impl FamilyReport {
    /// Whether the repository looks like this family (a build input is present).
    pub fn applies(&self) -> bool {
        !self.build_inputs_present.is_empty()
    }

    /// One `doctor` line.
    pub fn summary(&self) -> String {
        let binary = match (&self.binary_path, &self.version) {
            (Some(path), Some(version)) => format!("{} ({version})", path.display()),
            (Some(path), None) => path.display().to_string(),
            (None, _) => format!("{} not on PATH", self.family.binary),
        };
        let inputs = if self.applies() {
            self.build_inputs_present.join(", ")
        } else {
            "no build inputs".to_string()
        };
        let missing = if self.missing_prerequisites.is_empty() {
            String::new()
        } else {
            format!("; missing on PATH: {}", self.missing_prerequisites.join(", "))
        };
        format!(
            "{}: indexer {binary}; build inputs: {inputs}{missing}; command: `{}` -> {}",
            self.family.name, self.family.index_command, self.family.output
        )
    }
}

/// The first file named `binary` in `path_dirs` that is a regular file.
pub fn find_on_path(binary: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    path_dirs
        .iter()
        .map(|dir| dir.join(binary))
        .find(|candidate| std::fs::metadata(candidate).is_ok_and(|meta| meta.is_file()))
}

fn input_present(root: &Path, input: &str) -> bool {
    match input.strip_prefix("*.") {
        None => root.join(input).exists(),
        Some(extension) => std::fs::read_dir(root).is_ok_and(|mut entries| {
            entries.any(|entry| {
                entry
                    .ok()
                    .is_some_and(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some(extension))
            })
        }),
    }
}

/// Run `binary version_args` and return the first non-empty output line, or `None` when it does not
/// start, fails or takes longer than the probe timeout (the child is then killed).
fn probe_version(binary: &Path, version_args: &[&str]) -> Option<String> {
    let mut child = Command::new(binary)
        .args(version_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + VERSION_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(VERSION_POLL),
        }
    }
    let mut text = String::new();
    std::io::Read::read_to_string(child.stdout.as_mut()?, &mut text).ok()?;
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// Detect every family. `path_dirs` are the `PATH` directories (the caller reads the environment);
/// `with_versions` runs each found binary once with its version arguments.
pub fn detect(root: &Path, path_dirs: &[PathBuf], with_versions: bool) -> Vec<FamilyReport> {
    FAMILIES
        .iter()
        .map(|family| {
            let binary_path = find_on_path(family.binary, path_dirs);
            let version = binary_path
                .as_deref()
                .filter(|_| with_versions)
                .and_then(|path| probe_version(path, family.version_args));
            let build_inputs_present = family
                .build_inputs
                .iter()
                .copied()
                .filter(|input| input_present(root, input))
                .collect();
            let missing_prerequisites = family
                .prerequisites
                .iter()
                .copied()
                .filter(|binary| find_on_path(binary, path_dirs).is_none())
                .collect();
            FamilyReport {
                family,
                binary_path,
                version,
                build_inputs_present,
                missing_prerequisites,
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "toolchain_tests.rs"]
mod tests;
