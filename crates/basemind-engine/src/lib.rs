//! The basemind engine: the code map, git history, document and memory indexes, the scan pipeline
//! and the synchronous [`engine::Workspace`] operations over them. It names neither rmcp nor clap
//! (ADR-0039); the `basemind` crate puts the CLI, the MCP adapter and the daemon on top.
//!
//! The supported surface is [`api`]. Every other top-level module is an internal that the `basemind`
//! crate and the tools around it use: it is hidden from the documentation, and from the semver
//! checks, unless the `unstable-internals` feature is on, and carries no compatibility promise.

#![allow(missing_docs)]
// Module docs name the crate-private items they describe; the links serve readers of the source, and
// the published docs render them as plain text.
#![allow(rustdoc::private_intra_doc_links)]

#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod alloc_tag;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod allocator;
/// The supported surface of the engine: what an embedder may depend on.
pub mod api;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod backpressure;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod blob_gc_gate;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod boot_identity;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod call_control;
#[cfg(feature = "code-search")]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod chunk;
/// The scan pipeline's one chunked-drive primitive: a serial loop over weight-bounded chunks with
/// a parallel interior, so no phase holds an O(corpus) set of per-file results live.
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod chunk_drive;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod chunk_stamp;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod config;
/// Single-owner daemon lock + pidfile + the machine-wide, kind-tagged live-daemon registry and
/// ceiling, shared by every daemon family.
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod daemon_lock;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod data_root;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod deps_docs;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod disk_space;
/// The byte budget on document extractions in flight, so concurrent large documents cannot add up.
#[cfg(feature = "documents")]
pub(crate) mod doc_budget;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod drift;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod embed_observer;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod embed_progress;
#[cfg(feature = "intelligence")]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod embeddings;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod engine;
pub mod events;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod extract;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod gc_scheduler;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod git;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod git_cache;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod git_cache_disk;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod git_history;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod grammar_pins;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod hashing;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod index;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod index_archive;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod index_provenance;
/// Code-intelligence tier: scope/import-resolved navigation. Gated per-language on the
/// engine that backs it (`code-intel-js` = oxc). See `src/extract/locals.rs` for the
/// grammar-native intra-file layer that needs no feature flag.
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod intel;
#[cfg(feature = "intelligence")]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod lance;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod lane_gate;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod lang;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod lang_grammars;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod lang_rules;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod memory_probe;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod models;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod once_map;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod path;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod path_filter;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod permit_gate;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod pool_config;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod process_start;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod query;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod registry;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod retrieval_wiring;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scan_evidence;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scan_evidence_hosts;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scan_phase_peaks;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scan_retrieval;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_candidates;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_cap;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_checkout;
#[cfg(feature = "code-search")]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_code;
#[cfg(feature = "documents")]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_docs;
#[cfg(feature = "documents")]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_docs_lane;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_drive;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_embed_state;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_events;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_file;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_filter;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_flush;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub(crate) mod scanner_gate;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_hold;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_incremental;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_index_batch;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_integrity;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_lanes;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_lines;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_named;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_policy;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_read;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_sink;
mod scanner_source;
mod scanner_stamp;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod scanner_vectors;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod search;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod source_text;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod source_tree;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod spans;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_blob;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_blob_backend;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_blob_codec;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub(crate) mod store_blob_complete;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_blob_layout;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_blob_presence;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_blob_read;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_cache_admin;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_doc_tombstone;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc_budget;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc_groups;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc_legacy_views;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc_live;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc_namespaces;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc_protect;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc_workspace;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_gc_workspace_cap;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_group_live;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_group_sweep;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_hash_refs;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_key_order;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_layout;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_lock;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_lock_backend;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_pending;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod store_seed;
pub(crate) mod store_status_resolution;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod sysres;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod textmatch;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod thread_pool;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod upgrade_plan;
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod vector_backend;
#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod vector_backend_memory;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod version;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod watch_health;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub mod wire;
#[cfg(feature = "documents")]
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
pub(crate) mod worker_footprint;
#[cfg_attr(not(feature = "unstable-internals"), doc(hidden))]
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
