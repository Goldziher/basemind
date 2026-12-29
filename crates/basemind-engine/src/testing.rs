//! Test-only helpers exposed from the library so integration tests can mint cursors
//! without re-implementing the base64url + msgpack encoding. Not part of the stable API.

/// Build an in-memory cursor with the given `(offset, snapshot_id)`, returning the
/// opaque base64url string an MCP client would receive in `next_cursor`. Used by
/// the smoke tests to forge stale cursors and verify `cursor_invalidated` plumbing.
pub fn encode_in_memory_cursor(offset: u64, snapshot_id: u32) -> String {
    crate::engine::cursor::Cursor::encode_in_memory(offset, snapshot_id).0
}

/// End a test whose precondition is missing (a grammar, an embedding model): it fails unless
/// `allow` names a set environment variable, and a skip is then written straight to the process's
/// stderr, which libtest does not capture, so it shows in a passing run. A plain `eprintln!` and
/// `return` passed green having checked nothing, in CI as well.
pub fn unavailable(allow: &str, what: &str) {
    use std::io::Write as _;
    assert!(
        std::env::var_os(allow).is_some(),
        "{what}. Nothing was checked. Set {allow}=1 to skip this where it cannot be provided."
    );
    let _ = writeln!(std::io::stderr().lock(), "SKIP ({allow}): {what}");
}

/// Download every shipped override grammar (TypeScript among them) into the shared grammar cache, once
/// per test process, before a test starts a CLI that scans a repository holding such files. Cold, the
/// download runs inside the CLI under whatever load the suite puts on the machine and competes with
/// the other test binaries doing the same.
///
/// Returns the grammar cache's base directory
/// (`TREE_SITTER_LANGUAGE_PACK_CACHE_DIR`), for a test that runs a binary under its own data home and
/// so must point it at this cache.
///
/// # Panics
///
/// When the grammars cannot be fetched (offline with a cold cache, no network).
#[cfg(any(feature = "test-support", test))]
pub fn warm_grammars() -> Option<std::path::PathBuf> {
    crate::store_layout::init_isolated_cache();
    if let Err(error) = crate::lang::ensure_grammars() {
        panic!("pre-warming the grammar cache failed: {error}");
    }
    crate::config::engine::with(|config| config.grammars.cache_dir.clone())
}

/// `path` made canonical without the `\\?\` verbatim prefix Windows adds, which `git` rejects as an
/// argument (`git clone`, `git worktree add`).
///
/// # Panics
///
/// When `path` does not exist.
pub fn canonical_path(path: &std::path::Path) -> std::path::PathBuf {
    let canonical = path.canonicalize().expect("canonical path");
    match canonical.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => std::path::PathBuf::from(plain),
        _ => canonical,
    }
}

/// The null device, which `GIT_CONFIG_GLOBAL` takes as an empty global config (git and gix
/// both name it `nul` on Windows).
pub const NULL_DEVICE: &str = if cfg!(windows) { "nul" } else { "/dev/null" };

/// A `git` command isolated from the host's git configuration, so its `core.hooksPath`,
/// `commit.gpgsign`, `core.autocrlf` or `init.defaultBranch` cannot reach a test: no system
/// config, an empty global config, `HOME` and `XDG_CONFIG_HOME` in an empty directory of their
/// own (git's default ignore and attributes files live there), no config or repository selection
/// (`GIT_DIR`, `GIT_INDEX_FILE` and the like) passed down through the environment, and a fixed author and committer. A caller's own `.env` still overrides.
pub fn git_command() -> std::process::Command {
    let home = isolated_git_home();
    let mut command = std::process::Command::new("git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x");
    command
}

/// A repository at `<parent>/main` with one empty commit, and a linked worktree of it at
/// `<parent>/linked`: two worktrees of one repository group. Returns `(main, linked)`.
pub fn linked_worktrees(parent: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let git = |args: &[&str], cwd: &std::path::Path| {
        let out = git_command()
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap_or_else(|error| panic!("run git {args:?}: {error}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let main = parent.join("main");
    std::fs::create_dir(&main).unwrap_or_else(|error| panic!("create {}: {error}", main.display()));
    git(&["init", "-q", "-b", "main"], &main);
    git(&["commit", "-q", "--allow-empty", "-m", "init"], &main);
    let linked = parent.join("linked");
    let linked_arg = linked.to_string_lossy().into_owned();
    git(&["worktree", "add", "-q", linked_arg.as_str(), "-b", "linked"], &main);
    (main, linked)
}

/// The empty directory [`git_command`] points `HOME` at: created fresh for each test process,
/// shared by every test in it and never written to.
fn isolated_git_home() -> &'static std::path::Path {
    static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        tempfile::Builder::new()
            .prefix("basemind-test-git-home-")
            .tempdir()
            .unwrap_or_else(|error| panic!("create the isolated git home: {error}"))
    })
    .path()
}

#[cfg(test)]
pub(crate) mod git_fixture {
    use std::path::Path;

    /// Run `git args` in `root` with the host's configuration out of the way.
    pub(crate) fn git(root: &Path, args: &[&str]) {
        let output = super::git_command()
            .args(args)
            .current_dir(root)
            .output()
            .unwrap_or_else(|error| panic!("run git {args:?}: {error}"));
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Write `files` under `root` and commit them with `message`.
    pub(crate) fn commit(root: &Path, files: &[(&str, &[u8])], message: &str) {
        for (rel, bytes) in files {
            let file = root.join(rel);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(file, bytes).expect("write");
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", message]);
    }

    /// A fresh repository in a directory of its own, with no commit.
    pub(crate) fn empty_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-q", "-b", "main"]);
        dir
    }
}
