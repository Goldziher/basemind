//! The basemind engine: the code map, git history, document and memory indexes, the scan pipeline
//! and the synchronous [`engine::Workspace`] operations over them. It names neither rmcp nor clap
//! (ADR-0039); the `basemind` crate puts the CLI, the MCP adapter and the daemon on top.

#![allow(missing_docs)]
// Module docs name the crate-private items they describe; the links serve readers of the source, and
// the published docs render them as plain text.
#![allow(rustdoc::private_intra_doc_links)]

pub mod alloc_tag;
pub mod allocator;
pub mod backpressure;
pub mod blob_gc_gate;
/// The byte budget on document extractions in flight, so concurrent large documents cannot add up.
#[cfg(feature = "documents")]
pub(crate) mod doc_budget;
pub mod boot_identity;
#[cfg(feature = "code-search")]
pub mod chunk;
/// The scan pipeline's one chunked-drive primitive: a serial loop over weight-bounded chunks with
/// a parallel interior, so no phase holds an O(corpus) set of per-file results live.
pub mod chunk_drive;
pub mod config;
/// Single-owner daemon lock + pidfile + the machine-wide, kind-tagged live-daemon registry and
/// ceiling, shared by every daemon family.
pub mod daemon_lock;
pub mod data_root;
pub mod deps_docs;
pub mod disk_space;
pub mod drift;
pub mod embed_progress;
#[cfg(feature = "intelligence")]
pub mod embeddings;
pub mod engine;
pub mod extract;
pub mod gc_scheduler;
pub mod git;
pub mod git_cache;
pub mod git_cache_disk;
pub mod git_history;
pub mod hashing;
pub mod index;
pub mod index_archive;
/// Code-intelligence tier: scope/import-resolved navigation. Gated per-language on the
/// engine that backs it (`code-intel-js` = oxc). See `src/extract/locals.rs` for the
/// grammar-native intra-file layer that needs no feature flag.
pub mod intel;
#[cfg(feature = "intelligence")]
pub mod lance;
pub mod lang;
pub mod lang_grammars;
pub mod lang_rules;
pub mod memory_probe;
#[cfg(test)]
mod memory_probe_tests;
pub mod once_map;
pub mod path;
pub mod path_filter;
pub mod permit_gate;
pub mod pool_config;
pub mod process_start;
pub mod query;
pub mod registry;
pub mod retrieval_wiring;
pub mod scan_evidence;
pub mod scan_evidence_hosts;
pub mod scan_phase_peaks;
pub mod scan_retrieval;
pub mod scanner;
pub mod scanner_candidates;
#[cfg(feature = "code-search")]
pub mod scanner_code;
#[cfg(feature = "documents")]
pub mod scanner_docs;
#[cfg(feature = "documents")]
pub mod scanner_docs_lane;
pub mod scanner_drive;
pub mod scanner_file;
pub mod scanner_filter;
pub mod scanner_flush;
pub mod scanner_hold;
pub mod scanner_incremental;
pub mod scanner_index_batch;
pub mod scanner_integrity;
pub mod scanner_lanes;
pub mod scanner_lines;
pub mod scanner_named;
pub mod scanner_policy;
pub mod scanner_read;
pub mod scanner_vectors;
pub mod search;
pub mod source_text;
pub mod source_tree;
pub mod spans;
pub mod store;
pub mod store_blob;
pub mod store_blob_backend;
pub mod store_blob_codec;
pub mod store_blob_layout;
pub mod store_blob_presence;
pub mod store_cache_admin;
pub mod store_doc_tombstone;
pub mod store_gc;
pub mod store_gc_budget;
pub mod store_gc_groups;
pub mod store_gc_legacy_views;
pub mod store_gc_live;
pub mod store_gc_namespaces;
pub mod store_gc_protect;
pub mod store_gc_workspace;
pub mod store_gc_workspace_cap;
pub mod store_group_live;
pub mod store_group_sweep;
pub mod store_hash_refs;
pub mod store_key_order;
pub mod store_layout;
pub mod store_lock;
pub mod store_lock_backend;
pub mod store_pending;
pub mod sysres;
pub mod textmatch;
pub mod thread_pool;
pub mod upgrade_plan;
#[cfg(any(feature = "documents", feature = "code-search"))]
pub mod vector_backend;
#[cfg(any(feature = "documents", feature = "code-search"))]
pub mod vector_backend_memory;
pub mod version;
pub mod watch_health;
pub mod wire;
pub mod workspace_id;
pub use config::Config;

/// Test-only helpers exposed from the library so integration tests can mint cursors
/// without re-implementing the base64url + msgpack encoding. Not part of the stable API.
#[doc(hidden)]
pub mod testing {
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
}
