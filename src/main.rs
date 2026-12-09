mod main_rescan;
mod main_scan;
#[cfg(all(feature = "comms", any(unix, windows)))]
mod main_scan_forward;
use main_rescan::cmd_rescan;
use main_scan::{ScanOutput, cmd_scan};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use tracing_subscriber::{EnvFilter, prelude::*};

use basemind::config::overrides::DocumentsCliOverrides;
use basemind::config::{self, Config};
use basemind::render::{self, Verbosity};
use basemind::store::{LockHolder, Store};
use basemind::watcher::{BatchKind, WatchBatch};

mod comms_cli;
#[cfg(all(feature = "comms", any(unix, windows)))]
mod comms_stop;
mod doctor_cli;
mod lang_cli;
#[cfg(all(feature = "comms", any(unix, windows)))]
mod relay_refusal;
#[cfg(all(feature = "comms", unix))]
mod serve_lead;
#[cfg(all(feature = "comms", any(unix, windows)))]
mod serve_relay;
#[cfg(all(feature = "comms", any(unix, windows)))]
mod stdio_relay;

#[derive(Parser, Debug)]
#[command(
    name = "basemind",
    version,
    about = "Code map, document search, git history, memory and agent messaging for coding agents",
    long_about = None,
    arg = basemind::cli::help_json::flag()
)]
struct Cli {
    /// Repository root. Defaults to the current directory.
    #[arg(long, global = true)]
    root: Option<PathBuf>,

    /// Suppress all but hard failures and the summary.
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,

    /// Show every per-file result, including unchanged and skipped files.
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Force-disable ANSI colors. NO_COLOR env var is honored automatically.
    #[arg(long, global = true)]
    no_color: bool,

    /// Emit machine-readable JSON instead of the human-readable rendering. Applies to the tool
    /// subcommands (code / git / memory / docs / admin / status / cache), scan and rescan (the
    /// `index_rescan` response), the coordination groups (agent / workspace / comms / daemon),
    /// doctor and sessions. It is ignored, with a warning, on init / watch / hook / lang /
    /// completions / man / manual / statusline / serve.
    #[arg(long, global = true)]
    json: bool,

    /// Which view to query or serve. "working" (default) is the on-disk tree;
    /// "staged" is the git index; "rev-<sha7>" is a previously scanned rev. Used by
    /// the tool subcommands and `serve`; ignored — with a warning — elsewhere.
    #[arg(long, global = true, default_value_t = basemind::store::VIEW_WORKING.to_string())]
    view: String,

    /// Name this workspace's cache directory, lock and status by an id (1 to 128 characters of
    /// lowercase letters, digits, `.`, `_` and `-`) instead of a hash of its root. Used by the tool
    /// subcommands, `scan` / `rescan` and `serve`; ignored — with a warning — elsewhere.
    #[arg(long, global = true, value_name = "ID")]
    workspace_id: Option<String>,

    /// Name this workspace's repository group (its group index and memory notes) by an id, with the
    /// same rules as `--workspace-id`. Used by the tool subcommands, `scan` / `rescan` and `serve`;
    /// ignored — with a warning — elsewhere.
    #[arg(long, global = true, value_name = "ID")]
    group_id: Option<String>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Initialize (or refresh) basemind onboarding: write basemind.toml, inject a "prefer basemind
    /// over grep/read/git" rules block, and gitignore the `.local` files it writes. Re-runnable and
    /// idempotent.
    #[command(after_long_help = basemind::cli::help::INIT)]
    Init(basemind::cli::init::InitArgs),
    /// Run a one-shot scan over the repository and write the code map. With a basemind daemon
    /// running, a working-tree scan is forwarded to it, the workspace's writer.
    #[command(after_long_help = basemind::cli::help::SCAN)]
    Scan(ScanArgs),
    /// Re-index the working tree (full) or only the given paths (incremental). Use after
    /// edits, or to rebuild a stale/empty index without starting the server.
    #[command(after_long_help = basemind::cli::help::RESCAN)]
    Rescan(RescanArgs),
    /// Pay what one-shot scans left owed: a from-scratch git-history build, documents indexed
    /// without vectors and, with `[code_search] embed = true`, code chunks. `basemind scan` starts
    /// it in the background; run it by hand to finish the work in the foreground. Exits at once
    /// when one already runs.
    #[command(name = "embed-worker", hide = true)]
    EmbedWorker,
    /// Serve document extraction requests on stdin and stdout until stdin closes. A scan with
    /// `[documents] isolate = "process"` starts a pool of these; nothing else should.
    #[cfg(feature = "documents")]
    #[command(name = "extract-worker", hide = true)]
    ExtractWorker,
    /// Long-running watcher; keeps the code map current as files change.
    #[command(after_long_help = basemind::cli::help::WATCH)]
    Watch,
    /// Read the code map: outline, symbols, read, grep, search, refs, find (plus shorthands).
    #[command(subcommand)]
    Code(basemind::cli::code::CodeCmd),
    /// Git history / blame / diff queries.
    #[command(subcommand)]
    Git(basemind::cli::git::GitCmd),
    /// Shared agent memory (needs `--features memory`).
    #[command(subcommand)]
    Memory(basemind::cli::memory::MemoryCmd),
    /// Document search: PDFs, Office, HTML, Markdown, config and data files (needs `--features
    /// documents`).
    #[command(subcommand)]
    Docs(basemind::cli::docs::DocsCmd),
    /// Repository identity, telemetry, token counting and retrieval evaluation.
    #[command(subcommand)]
    Admin(basemind::cli::admin::AdminCmd),
    /// Manage the git pre-commit hook that runs `basemind scan --staged`.
    Hook {
        #[command(subcommand)]
        action: basemind::cli::hook::HookCmd,
    },
    /// Check this installation and workspace: root, config, index, grammars, hook, daemon. Exits 1
    /// when a check fails.
    #[command(after_long_help = basemind::cli::help::DOCTOR)]
    Doctor,
    /// Index health for this workspace: file counts, languages, scan age.
    #[command(after_long_help = basemind::cli::help::STATUS)]
    Status,
    /// The repository's shape in one call: languages, top-level layout, build manifests and entry
    /// points, the largest and most-imported files, HTTP routes, naming conventions, recent commits.
    #[command(after_long_help = basemind::cli::help::OVERVIEW)]
    Overview(basemind::cli::overview::OverviewArgs),
    /// Print a shell completion script to stdout (`basemind completions zsh > _basemind`).
    #[command(after_long_help = basemind::cli::help::COMPLETIONS)]
    Completions {
        /// Shell to generate completions for.
        shell: clap_complete::Shell,
    },
    /// Print the man page (roff) to stdout (`basemind man > basemind.1`).
    #[command(after_long_help = basemind::cli::help::MAN)]
    Man,
    /// Print the offline manual: the overview and topic list, or one topic's page. Needs no index.
    #[command(after_long_help = basemind::cli::help::MANUAL)]
    Manual(basemind::cli::manual::ManualArgs),
    /// Manage downloaded tree-sitter grammars.
    Lang {
        #[command(subcommand)]
        action: LangCmd,
    },
    /// Run an MCP server for a stdio client: ensure the daemon (the real server) is up, then relay
    /// this process's stdin/stdout to it. HTTP-native clients skip this and dial the daemon URL
    /// directly (see `daemon ensure`).
    #[command(after_long_help = basemind::cli::help::SERVE)]
    Serve {
        /// Host the agent-launch supervisor in this process (ADR-0040): answer `agent_launch` and
        /// `agent_stop` on this stdio, as the operator's user-level agents.toml allows. Without
        /// that file launching stays off and the tools are not listed. Unix only.
        #[arg(long)]
        lead: bool,
        /// Read the operator's agent-launch policy from this absolute file instead of the
        /// user-level agents.toml, to try `agent_launch` against a throwaway policy. The file must
        /// pass the same checks (owned by you, writable by nobody else, outside the workspace); a
        /// warning on stderr names it. Needs `--lead`.
        #[arg(long, requires = "lead", value_name = "FILE")]
        agents_policy: Option<std::path::PathBuf>,
    },
    /// Print a compact one-line summary of the daemon's currently-hot workspaces, for a shell
    /// statusline. Fast and silent: prints nothing and exits 0 when no daemon is running.
    #[command(after_long_help = basemind::cli::help::STATUSLINE)]
    Statusline,
    /// Tool-use counts from the local Claude Code and Codex transcripts of this repository and its
    /// worktrees, subagents listed with their parent session: basemind calls against shell searches
    /// and whole-file reads. Counts and paths only. Sessions of a worktree that has been removed
    /// are not counted.
    #[command(after_long_help = basemind::cli::help::SESSIONS)]
    Sessions(basemind::cli::sessions::SessionsArgs),
    /// Manage the machine-global caches (gc / stats / clear). Runs in this process, never through
    /// the daemon.
    #[command(subcommand)]
    Cache(basemind::cli::admin::CacheCmd),
    /// Carry a workspace's index, file map and blobs to another data home: `export` writes an archive,
    /// `import` reads one. Runs in this process, offline.
    #[command(subcommand)]
    Index(basemind::cli::index::IndexCmd),
    /// Before a release-minor rebuild: `--plan` prints, per repository group and workspace, what
    /// the next scan rebuilds, the bytes freed and needed, and a scan estimate. Offline, read-only.
    #[command(after_long_help = basemind::cli::help::UPGRADE)]
    Upgrade(basemind::cli::upgrade::UpgradeArgs),
    /// List the embedding, reranker and tokenizer models this build downloads, or fetch them ahead
    /// of use into the model cache (`models list` / `models prefetch`).
    #[command(subcommand)]
    Models(basemind::cli::models::ModelsCmd),
    /// Manage the user-global agent-comms broker daemon (needs `--features comms`).
    #[cfg(all(feature = "comms", any(unix, windows)))]
    Comms {
        #[command(subcommand)]
        action: CommsLifecycleCmd,
    },
    /// Agent messaging: post, read and manage threads with the other agents of this repository
    /// (needs `--features comms`). Mirrors the `agent_post`, `agent_inbox` and `agent_threads` MCP
    /// tools, plus `status`, `cleanup` and the hooks' `hook`.
    #[cfg(all(feature = "comms", any(unix, windows)))]
    Agent {
        #[command(subcommand)]
        action: basemind::cli::agent::AgentCmd,
    },
    /// Machine-registry listings: workspaces / worktrees / branches (needs `--features comms`).
    /// Talks to the broker daemon directly, like `comms`.
    #[cfg(all(feature = "comms", any(unix, windows)))]
    Workspace {
        #[command(subcommand)]
        action: basemind::cli::registry::WorkspaceCmd,
    },
    /// Manage the daemon that hosts the streamable-HTTP MCP transport (needs `--features comms`).
    #[cfg(all(feature = "comms", any(unix, windows)))]
    Daemon {
        #[command(subcommand)]
        action: DaemonCmd,
    },
}

/// Subcommands for `basemind daemon`: the streamable-HTTP MCP transport lifecycle.
#[cfg(all(feature = "comms", any(unix, windows)))]
#[derive(Subcommand, Debug)]
enum DaemonCmd {
    /// Ensure the daemon is running and its HTTP transport is ready, then print the base MCP URL.
    /// Idempotent — a no-op when a current daemon already answers.
    #[command(after_long_help = basemind::cli::help::DAEMON_ENSURE)]
    Ensure,
}

/// Subcommands for `basemind comms`: the broker daemon's lifecycle only.
///
/// These manage the singleton broker process (`Daemon`/`Start`/`Stop`/`Status`/`Doctor`). The agent
/// messaging commands live in their own group, `basemind agent` (see `cli::agent`).
#[cfg(all(feature = "comms", any(unix, windows)))]
#[derive(Subcommand, Debug)]
enum CommsLifecycleCmd {
    /// Run the broker loop: bind the singleton socket, serve front-ends, block until shutdown.
    #[command(after_long_help = basemind::cli::help::COMMS_DAEMON)]
    Daemon,
    /// Ensure the daemon is running (spawn if needed); noop when already alive.
    #[command(after_long_help = basemind::cli::help::COMMS_START)]
    Start,
    /// Ask the running daemon to drain and stop. With `--all`, stop EVERY live daemon of this
    /// version's protocol generation on this machine, not just the one for the current comms dir.
    #[command(after_long_help = basemind::cli::help::COMMS_STOP)]
    Stop {
        /// Stop every live daemon of this protocol generation on this machine, not just the current one.
        #[arg(long)]
        all: bool,
    },
    /// Report the daemon's pid, version, build, protocol generation, uptime and agent-store state.
    #[command(after_long_help = basemind::cli::help::COMMS_STATUS)]
    Status,
    /// List every live daemon of this version's protocol generation on this machine (pid / comms
    /// dir / version / uptime) and flag any pile-up over the ceiling. Prunes dead registry entries
    /// as a side effect. Reports process liveness only unless --probe is given.
    #[command(after_long_help = basemind::cli::help::COMMS_DOCTOR)]
    Doctor {
        /// Also ask each comms daemon whether it can actually serve, and report the verdict per
        /// row. Off by default so the plain report stays RPC-free and safe on a wedged machine.
        #[arg(long)]
        probe: bool,
        /// Acknowledge and delete the records of scans whose process died without unwinding.
        #[arg(long)]
        clear_fatal: bool,
    },
    /// Remove rendezvous directories no daemon uses: other protocol generations' and the files
    /// releases up to 0.33 left in the comms directory, when unlocked and idle for 30 days.
    #[command(after_long_help = basemind::cli::help::COMMS_CLEANUP)]
    Cleanup {
        /// List what would be removed, with sizes, and remove nothing.
        #[arg(long)]
        dry_run: bool,
        /// Idle days after which an unlocked rendezvous is removed. With 0, the comms store of
        /// another release, messages included, is removed as soon as no daemon of it is running.
        #[arg(long, value_name = "DAYS", default_value_t = 30)]
        older_than: u64,
    },
}

#[derive(clap::Args, Debug)]
struct ScanArgs {
    /// Index the git staging area instead of the working tree. Used by the
    /// pre-commit hook so the cache reflects what's about to be committed.
    /// Mutually exclusive with --rev.
    #[arg(long, conflicts_with = "rev")]
    staged: bool,
    /// Index the tree at the given revision (HEAD, branch name, sha, HEAD~3).
    /// Written as the `rev-<sha7>` view in the machine-global workspace cache, separate from the
    /// working-tree view.
    #[arg(long, value_name = "REV")]
    rev: Option<String>,
    /// Skip building the git-history index after the scan (overrides config). The history tools
    /// then fall back to the live walk. Equivalent to `BASEMIND_GH_INDEX=0`.
    #[arg(long)]
    no_git_history: bool,
    /// Wipe and fully rebuild the git-history index instead of incrementally syncing it. Use after
    /// a history rewrite if revalidation didn't already trigger a rebuild.
    #[arg(long)]
    rebuild_git_history: bool,
    /// Document-tier overrides. Every flag in this group corresponds to a
    /// `[documents.…]` TOML key and a `BASEMIND_DOCUMENTS_…` env var.
    #[command(flatten)]
    documents: DocumentsCliOverrides,
}

#[derive(clap::Args, Debug)]
struct RescanArgs {
    /// Repo-relative paths to re-index incrementally. When omitted the entire working tree is
    /// re-indexed, skipping unchanged files. Paths are forward-slash with no leading `/`.
    #[arg(value_name = "PATH")]
    paths: Vec<String>,
    /// Skip building the git-history index after the rescan (overrides config).
    #[arg(long)]
    no_git_history: bool,
    /// Wipe and fully rebuild the git-history index instead of incrementally syncing it.
    #[arg(long)]
    rebuild_git_history: bool,
}

#[derive(Subcommand, Debug)]
enum LangCmd {
    /// Show installed grammars and where they live.
    #[command(after_long_help = basemind::cli::help::LANG_LIST)]
    List,
    /// Force-download all supported grammars, plus any `[languages.<name>] preload = true` from
    /// basemind.toml (no-op if already cached).
    #[command(after_long_help = basemind::cli::help::LANG_INSTALL)]
    Install,
    /// Delete the grammar cache. Next run will redownload.
    #[command(after_long_help = basemind::cli::help::LANG_CLEAN)]
    Clean {
        /// Delete the cache while grammars are offline, where it cannot be downloaded again.
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

/// Default tracing directive when `RUST_LOG` is unset, derived from the parsed
/// verbosity. `--quiet` raises the threshold to `warn` so subsystem INFO logs are
/// suppressed during a scan; `--verbose` lowers it to `debug`; otherwise `info`, with
/// [`CHATTY_DEPENDENCIES`] at `warn`.
/// An explicit `RUST_LOG` always wins (callers honor it before this fallback).
fn default_log_directive(verbosity: Verbosity) -> &'static str {
    match verbosity {
        Verbosity::Quiet => "warn",
        Verbosity::Default => CHATTY_DEPENDENCIES,
        Verbosity::Verbose => "debug",
    }
}

/// `info`, except for dependencies that log their own internals at INFO on every call. A target
/// directive matches by prefix, so `lance` also covers `lancedb` and the `lance_*` crates, which
/// log each dataset load, commit, deletion and query plan; `rmcp` logs every session's handshake,
/// the client's whole `initialize` request included, and its close; `fjall` and `lsm_tree` log one
/// recovery line per keyspace on every open, 25 to 65 per CLI call. The daemon's stderr is
/// `daemon.log`, and under a soak these lines were 93% of it, about 1.2 MiB a minute.
const CHATTY_DEPENDENCIES: &str = "info,lance=warn,rmcp=warn,fjall=warn,lsm_tree=warn";

// mimalloc (why: `basemind::allocator`); the leak-check build (`system-allocator`) keeps the system
// allocator so `leaks` and valgrind can scan the whole heap.
#[cfg(not(feature = "system-allocator"))]
#[global_allocator]
static GLOBAL: basemind::allocator::MiMalloc = basemind::allocator::MiMalloc;

/// Stack of the thread every command runs on, the main-thread size Linux and macOS give.
///
/// The main thread's stack is the one the platform picks (1 MiB on Windows, 8 MiB on Linux and
/// macOS); every thread Rust spawns gets an explicit size. Clap's derive builds the whole command
/// tree in nested generated functions whose unoptimized frames grow by kilobytes per flag (about
/// 1 MiB in a debug build), so on the main thread Windows overflowed where Unix had room. Running
/// on a sized thread gives every platform the same stack.
const CLI_STACK_SIZE: usize = 8 * 1024 * 1024;

/// Exit-code contract: see [`basemind::cli::exit`].
fn main() -> std::process::ExitCode {
    // First, before argument parsing, logging or the runtime: a lead seals itself so no process of
    // the same user can write requests into its stdin through /proc in the meantime.
    #[cfg(all(feature = "comms", unix))]
    serve_lead::seal_if_lead();
    // SAFETY: the command thread below is the process's second thread; none exists yet.
    unsafe { basemind::cli::env_config::export_model_hub_offline() };
    let outcome = std::thread::Builder::new()
        .name("basemind-cli".to_owned())
        .stack_size(CLI_STACK_SIZE)
        .spawn(run)
        .map_err(|error| anyhow::Error::new(error).context("start the command thread"))
        .and_then(|cli| cli.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {}", basemind::cli::exit::render(&error));
            std::process::ExitCode::from(basemind::cli::exit::exit_code_for(&error))
        }
    }
}

fn run() -> Result<()> {
    basemind::alloc_tag::retag_heap_pages();
    let process_started = std::time::Instant::now();
    // Before parsing: a command missing its required arguments still describes itself, and the
    // answer touches no workspace. ~keep
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(help) = basemind::cli::help_json::requested(&mut Cli::command(), &args) {
        return basemind::cli::render::render_json(&help, &mut std::io::stdout().lock());
    }
    // ~keep Parsed by hand so `scan` can tell a flag the user typed from a default or env value.
    let matches = basemind::config::overrides::ignore_blank_boolean_env(Cli::command()).get_matches_from(&args);
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let verbosity = Verbosity::from_flags(cli.quiet, cli.verbose);

    // The guard flushes the trace file when `run` returns, on success, error or cancellation alike.
    let (chrome_layer, _trace_guard) = basemind::chrome_trace::layer().unzip();
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_writer(std::io::stderr)
                .with_filter(
                    EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| EnvFilter::new(default_log_directive(verbosity))),
                ),
        )
        .with(chrome_layer)
        .with(basemind::otel::layer())
        .init();
    let _otel = basemind::otel::guard();
    // Before any command touches the data home: every layer below reads this, not the environment.
    // The status line and the hooks run on every prompt and tool call; their output is not the
    // place for a misset variable's warning, which every other command prints. ~keep
    let _engine = if matches!(cli.cmd, Cmd::Statusline | Cmd::Hook { .. }) {
        basemind::cli::env_config::install_from_env_quietly()?
    } else {
        basemind::cli::env_config::install_from_env()?
    };

    // Every process that may build an ONNX session bounds its memory before the first one exists. The
    // comms daemon applies its own (tighter) thread cap in `comms_daemon::run`, and a one-shot scan its
    // own (wider) one in `cmd_scan` once its config is loaded; both must win.
    #[cfg(feature = "intelligence")]
    {
        #[cfg(all(feature = "comms", any(unix, windows)))]
        let is_comms = matches!(cli.cmd, Cmd::Comms { .. });
        #[cfg(not(all(feature = "comms", any(unix, windows))))]
        let is_comms = false;
        if !is_comms && !matches!(cli.cmd, Cmd::Scan(_)) {
            basemind::embeddings::bound_ort_memory(basemind::embeddings::ort_intra_threads(
                basemind::embeddings::EmbedProcess::Interactive,
                0,
                rayon::current_num_threads(),
            ));
        }
    }

    let no_color = cli.no_color;
    let start = match cli.root.clone() {
        // Whether the path must exist is decided where it is consumed (`build_tools` for a query,
        // `guard_workspace_root` for a scan), so commands that do not open a workspace still read a
        // `--root` that names something they create (`init`) or diagnose (`doctor`).
        Some(p) => p.canonicalize().unwrap_or(p),
        None => std::env::current_dir().context("read the current directory (pass --root to name the repository)")?,
    };
    // Only widen a root that is a directory. A missing `--root` must reach the verdict as the path
    // the caller named: widening it would let a typo under a `basemind.toml` ancestor resolve to
    // that ancestor and query the wrong workspace instead of failing.
    let root = if start.is_dir() {
        basemind::config::discover_root_with_basemind(&start)
    } else {
        start.clone()
    };
    if root != start {
        tracing::info!(
            resolved_root = %root.display(),
            from = "ancestor basemind.toml",
            "resolved repo root upward"
        );
    }

    let json = cli.json;
    let view = cli.view.clone();
    let workspace_id = cli.workspace_id.clone();
    let group_id = cli.group_id.clone();
    warn_ignored_global_flags(&cli.cmd, json, &view, workspace_id.as_deref(), group_id.as_deref());
    let dispatch = |tc| {
        basemind::cli::run(
            &root,
            &view,
            workspace_id.as_deref(),
            group_id.as_deref(),
            DocumentsCliOverrides::default(),
            json,
            process_started,
            tc,
        )
    };
    let scan_output = ScanOutput {
        verbosity,
        no_color,
        json,
    };
    let _command = basemind::otel::enter_command(matches.subcommand_name());
    let outcome: Result<()> = match cli.cmd {
        Cmd::Init(args) => {
            // `init` writes its scaffold into the directory it names; it never creates one. Refuse a
            // missing path here so the caller reads why instead of a walk error naming a missing tree.
            if !start.is_dir() {
                return Err(basemind::cli::exit::CliExit::usage(format!(
                    "--root {}: no such directory",
                    start.display()
                )));
            }
            basemind::cli::init::run(&basemind::config::init_root(&start), &args)
        }
        Cmd::Scan(args) => {
            let scan_matches = matches.subcommand_matches("scan").unwrap_or(&matches);
            cmd_scan(
                &root,
                workspace_id.as_deref(),
                group_id.as_deref(),
                &args,
                scan_matches,
                scan_output,
            )
        }
        Cmd::Rescan(args) => cmd_rescan(&root, workspace_id.as_deref(), group_id.as_deref(), &args, scan_output),
        Cmd::EmbedWorker => cmd_embed_worker(&root, workspace_id.as_deref(), group_id.as_deref(), verbosity),
        #[cfg(feature = "documents")]
        Cmd::ExtractWorker => basemind::extract::doc_worker::serve(std::io::stdin().lock(), std::io::stdout().lock()),
        Cmd::Watch => cmd_watch(&root, verbosity, no_color),
        Cmd::Code(c) => {
            let _ = basemind::lang::ensure_grammars();
            dispatch(basemind::cli::ToolCmd::Code(c))
        }
        Cmd::Git(g) => dispatch(basemind::cli::ToolCmd::Git(g)),
        Cmd::Memory(m) => dispatch(basemind::cli::ToolCmd::Memory(m)),
        Cmd::Docs(d) => dispatch(basemind::cli::ToolCmd::Docs(d)),
        Cmd::Admin(a) => dispatch(basemind::cli::ToolCmd::Admin(a)),
        Cmd::Hook { action } => basemind::cli::hook::run(&root, action),
        Cmd::Doctor => doctor_cli::cmd_doctor(&root, json),
        Cmd::Status => {
            let _ = basemind::lang::ensure_grammars();
            dispatch(basemind::cli::ToolCmd::Status)
        }
        Cmd::Overview(args) => dispatch(basemind::cli::ToolCmd::Overview(args)),
        Cmd::Completions { shell } => {
            // Buffered so a closed pipe (`| head`) is a quiet error, not clap_complete's write panic.
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "basemind", &mut script);
            std::io::Write::write_all(&mut std::io::stdout(), &script).map_err(Into::into)
        }
        Cmd::Man => clap_mangen::Man::new(Cli::command())
            .render(&mut std::io::stdout())
            .map_err(Into::into),
        Cmd::Manual(args) => basemind::cli::manual::run(&args),
        Cmd::Lang { action } => match action {
            LangCmd::List => lang_cli::cmd_lang_list(no_color),
            LangCmd::Install => lang_cli::cmd_lang_install(&root, verbosity, no_color),
            LangCmd::Clean { yes } => lang_cli::cmd_lang_clean(yes),
        },
        Cmd::Serve { lead, agents_policy } => cmd_serve(
            &root,
            &view,
            workspace_id.as_deref(),
            group_id.as_deref(),
            lead,
            agents_policy.as_deref(),
        ),
        Cmd::Cache(action) => basemind::cli::run_cache(&root, action, json),
        Cmd::Index(cmd) => basemind::cli::index::run(&cmd, &root, &view, json, &mut std::io::stdout().lock()),
        Cmd::Upgrade(args) => basemind::cli::upgrade::run(&args, json, &mut std::io::stdout().lock()),
        Cmd::Models(action) => basemind::cli::models::run(action, json, &mut std::io::stdout().lock()),
        Cmd::Sessions(args) => basemind::cli::sessions::run(&root, json, &args),
        // An explicit `--root` selects the per-repo line for that (resolved) workspace; bare
        // `basemind statusline` keeps the daemon hot-workspace summary.
        Cmd::Statusline => comms_cli::cmd_statusline(cli.root.as_ref().map(|_| root.as_path())),
        #[cfg(all(feature = "comms", any(unix, windows)))]
        Cmd::Comms { action } => comms_cli::cmd_comms(action, json),
        #[cfg(all(feature = "comms", any(unix, windows)))]
        Cmd::Agent { action } => basemind::cli::agent::run(&root, json, action),
        #[cfg(all(feature = "comms", any(unix, windows)))]
        Cmd::Workspace { action } => basemind::cli::registry::run(json, action),
        #[cfg(all(feature = "comms", any(unix, windows)))]
        Cmd::Daemon { action } => comms_cli::cmd_daemon(action, json),
    };
    outcome.map_err(|error| basemind::cli::spelling::respell(error, &Cli::command(), &matches))
}

/// Emit a `WARN` when a global flag was supplied to a subcommand that does not
/// consume it. `--view` affects the tool subcommands, the coordination groups and `serve`;
/// `--workspace-id` / `--group-id` the tool subcommands, `scan` / `rescan` and `serve`; `--json` the tool subcommands,
/// the coordination groups, `sessions`, `scan`, `rescan` and `models`. Everything else ignores them,
/// so warning prevents a no-op flag from looking effective.
fn warn_ignored_global_flags(cmd: &Cmd, json: bool, view: &str, workspace_id: Option<&str>, group_id: Option<&str>) {
    let consumes_json = matches!(
        cmd,
        Cmd::Code(_)
            | Cmd::Git(_)
            | Cmd::Memory(_)
            | Cmd::Docs(_)
            | Cmd::Admin(_)
            | Cmd::Cache(_)
            | Cmd::Upgrade(_)
            | Cmd::Index(_)
            | Cmd::Status
            | Cmd::Overview(_)
            | Cmd::Doctor
    );
    #[cfg(all(feature = "comms", any(unix, windows)))]
    let consumes_json = consumes_json
        || matches!(
            cmd,
            Cmd::Comms { .. } | Cmd::Agent { .. } | Cmd::Workspace { .. } | Cmd::Daemon { .. }
        );
    let consumes_view = consumes_json || matches!(cmd, Cmd::Serve { .. });
    let consumes_json =
        consumes_json || matches!(cmd, Cmd::Sessions(_) | Cmd::Scan(_) | Cmd::Rescan(_) | Cmd::Models(_));

    if json && !consumes_json {
        tracing::warn!("--json has no effect on this subcommand; ignoring");
    }
    if view != basemind::store::VIEW_WORKING && !consumes_view {
        tracing::warn!(view = %view, "--view has no effect on this subcommand; ignoring");
    }
    let consumes_identity = matches!(
        cmd,
        Cmd::Code(_)
            | Cmd::Git(_)
            | Cmd::Memory(_)
            | Cmd::Docs(_)
            | Cmd::Admin(_)
            | Cmd::Status
            | Cmd::Overview(_)
            | Cmd::Scan(_)
            | Cmd::Rescan(_)
            | Cmd::EmbedWorker
            | Cmd::Serve { .. }
    );
    if (workspace_id.is_some() || group_id.is_some()) && !consumes_identity {
        tracing::warn!("--workspace-id/--group-id name the workspace a tool command or `serve` opens; ignoring");
    }
}

/// Download the grammars not yet cached, reporting any download on `out`.
fn bootstrap_grammars(out: &mut impl std::io::Write, verbosity: Verbosity) -> Result<()> {
    let summary = basemind::lang::ensure_grammars().map_err(|e| anyhow::anyhow!("grammar bootstrap failed: {e}"))?;
    render::render_grammar_bootstrap(out, &summary, verbosity);
    Ok(())
}

/// `basemind embed-worker`: pay the git-history build and the vectors the scans of `root` left
/// owed, then exit.
fn cmd_embed_worker(
    root: &std::path::Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    verbosity: Verbosity,
) -> Result<()> {
    let identity = resolve_identity(root, workspace_id, group_id)?;
    let cache_dir = basemind::store::workspace_cache_dir_of(&identity.workspace);
    let root = &guard_workspace_root(root, Some(&cache_dir))?;
    bootstrap_grammars(&mut std::io::sink(), verbosity)?;
    let config = load_or_default(root)?;
    let Some(report) = basemind::cli::embed_worker::run_with_ids(root, workspace_id, group_id, &config)? else {
        return Ok(());
    };
    tracing::info!(
        settled = report.documents_settled,
        owed = report.documents_owed,
        whole_pass = report.whole_pass,
        stopped = report.stopped,
        daemon = report.daemon,
        history_commits = ?report.history_commits,
        "background pass finished"
    );
    Ok(())
}

fn load_or_default(root: &std::path::Path) -> Result<Config> {
    load_or_default_with(root, None)
}

/// Refuse a workspace root that is not a project (issue #62), returning the RESOLVED root the
/// caller must use from here on. Root discovery still falls back to the start directory, so a host
/// launched at `/` (or any stray directory) resolves to a root that basemind would open read-write
/// and walk in full. Every verb that opens a root for indexing — and `serve`, which does it a hop
/// away in the daemon — gates on this first, so the operator gets the guidance instead of an OOM.
///
/// Rebinding `root` to the returned path is load-bearing, not cosmetic: it is what guarantees the
/// path that was checked is the path that gets opened, closing the check-one-path-open-another gap
/// that let `/..` past a purely syntactic filesystem-root test.
///
/// `cache_dir` is the workspace's cache directory when the caller named one through its identity:
/// the grandfather record and the env hatch's admission live there, not in the root-derived
/// directory of a different workspace.
fn guard_workspace_root(root: &std::path::Path, cache_dir: Option<&std::path::Path>) -> Result<PathBuf> {
    let verdict = match cache_dir {
        Some(dir) => config::root_guard::workspace_root_verdict_at(root, dir),
        None => config::root_guard::workspace_root_verdict(root),
    };
    verdict.map_err(|refusal| basemind::cli::exit::CliExit::usage(config::root_guard::refusal_message(root, refusal)))
}

/// Variant of [`load_or_default`] that also applies a CLI override layer through
/// the layered merger. Used by `scan` / `serve` to flow `#[command(flatten)]`
/// flags down to the resolved config.
fn load_or_default_with(root: &std::path::Path, cli: Option<DocumentsCliOverrides>) -> Result<Config> {
    match config::overrides::load_with_overrides(root, None, cli) {
        Ok(loaded) => Ok(loaded.config),
        Err(config::ConfigError::NotFound(_)) => {
            tracing::info!("no basemind.toml; using defaults");
            Ok(config::default_for_root(root))
        }
        Err(e) => Err(anyhow::anyhow!(e)),
    }
}

/// Open the store for a writer command (`scan` / `rescan`), translating lock contention
/// into actionable guidance. Two distinct holders can deny the lock — our own `fs2`
/// advisory lock and Fjall's internal exclusive open lock — and a raw `FjallError: Locked`
/// or bare "Locked" is opaque to a user whose editor plugin is quietly running `serve`.
/// `is_lock_contention` collapses both into one friendly message that leads with what to
/// do; the underlying `StoreError` is preserved as the error source (visible under `-v` /
/// the full anyhow chain) so we never swallow the cause.
fn open_store_for_write(
    root: &std::path::Path,
    identity: &basemind::workspace_id::StoreIdentity,
    view: &str,
    what: &str,
    holder: LockHolder,
) -> Result<Store> {
    Store::open_with_identity(root, view, holder, identity.clone()).map_err(|err| {
        if err.is_lock_contention() {
            anyhow::Error::new(err).context(basemind::store::LOCK_CONTENTION_HELP.to_string())
        } else {
            anyhow::Error::new(err).context(format!("open store ({what})"))
        }
    })
}

/// Pre-flight the store write lock before a CLI `scan` / `rescan`. When a live basemind process
/// already holds it — overwhelmingly the "editor plugin runs `serve` while the user (or another
/// plugin command) runs `scan`" double-run — return an actionable message so the caller prints it
/// and exits cleanly, instead of blocking on the acquire retries and then failing with a raw lock
/// error. `None` means the lock is free (proceed); the acquire still handles the probe→acquire race
/// reactively via [`basemind::store::LOCK_CONTENTION_HELP`].
fn writer_collision_notice(identity: &basemind::workspace_id::StoreIdentity) -> Option<String> {
    let basemind_dir = basemind::store::workspace_cache_dir_of(&identity.workspace);
    match basemind::store::probe_writer_lock(&basemind_dir) {
        basemind::store::WriterProbe::Free => None,
        // The background embedding worker gives the lock up when the store open asks for it.
        basemind::store::WriterProbe::Held { holder: Some(meta) }
            if meta.command == LockHolder::EmbedWorker.command() =>
        {
            None
        }
        basemind::store::WriterProbe::Held { holder: Some(meta) } => Some(format!(
            "`{}` (pid {}) is already running against this repo and keeping the index fresh — \
             running this directly is unnecessary and would collide with it. Use `basemind rescan` \
             (forwarded to the daemon when one is running) to refresh the index, or stop it first.",
            meta.command, meta.pid
        )),
        basemind::store::WriterProbe::Held { holder: None } => Some(basemind::store::LOCK_CONTENTION_HELP.to_string()),
    }
}

/// The identity a writer command opens under: the caller's ids when it named them, else the
/// root-derived key. A bad id is a usage error before any lock or directory is touched.
fn resolve_identity(
    root: &std::path::Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
) -> Result<basemind::workspace_id::StoreIdentity> {
    let workspace = workspace_id
        .map(basemind::workspace_id::WorkspaceId::new)
        .transpose()
        .map_err(|error| basemind::cli::exit::CliExit::usage(error.to_string()))?;
    let group = group_id
        .map(basemind::workspace_id::GroupId::new)
        .transpose()
        .map_err(|error| basemind::cli::exit::CliExit::usage(error.to_string()))?;
    Ok(basemind::workspace_id::StoreIdentity::resolve(root, workspace, group))
}

fn cmd_watch(root: &std::path::Path, verbosity: Verbosity, no_color: bool) -> Result<()> {
    let root = &guard_workspace_root(root, None)?;
    bootstrap_grammars(&mut render::stdout(no_color), verbosity)?;
    let config = Arc::new(load_or_default(root)?);
    let store = Arc::new(Mutex::new(
        Store::open_with_holder(root, basemind::store::VIEW_WORKING, LockHolder::Watch).context("open store")?,
    ));
    // Each watcher batch writes blobs without an fsync and leaves no breadcrumb: if the machine goes
    // down under this process, the marker asks the next scan to verify them. ~keep
    #[cfg(any(unix, windows))]
    let _hosting = basemind::scan_evidence::HostingMarker::begin();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let store_w = Arc::clone(&store);
    let config_w = Arc::clone(&config);
    let root_buf = root.to_path_buf();
    let watcher_handle = std::thread::spawn(move || {
        let mut stdout = render::stdout(no_color);
        let cb: basemind::watcher::BatchCallback = Box::new(move |batch: WatchBatch<'_>| match batch.kind {
            BatchKind::InitialScan => {
                render::render_files(&mut stdout, batch.results, verbosity);
                render::render_summary(&mut stdout, &batch.report.stats, verbosity);
                render::render_resolution_degraded(&mut stdout, batch.report.resolution_degraded.as_ref(), verbosity);
            }
            BatchKind::Incremental { paths } => {
                render::render_batch_header(&mut stdout, paths, verbosity);
                render::render_files(&mut stdout, batch.results, verbosity);
            }
            BatchKind::FullRescan => {
                render::render_files(&mut stdout, batch.results, verbosity);
                render::render_summary(&mut stdout, &batch.report.stats, verbosity);
                render::render_resolution_degraded(&mut stdout, batch.report.resolution_degraded.as_ref(), verbosity);
            }
        });
        basemind::watcher::watch(&root_buf, store_w, config_w, shutdown_rx, cb)
    });

    runtime.block_on(async {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("ctrl-c received; shutting down");
        let _ = shutdown_tx.send(());
    });
    match watcher_handle.join() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(anyhow::anyhow!(e)),
        Err(_) => Err(anyhow::anyhow!("watcher thread panicked")),
    }
}

/// Dispatch `basemind serve`: a thin stdio↔daemon relay, not a server in its own right.
///
/// The comms daemon is the sole MCP server — it hosts the rmcp router over BOTH a Unix-socket relay
/// and a streamable-HTTP front-end. This verb ensures that daemon is up, then byte-pumps this
/// process's stdin/stdout to the daemon's relay socket, so any MCP client that speaks stdio reaches
/// the daemon-hosted router. The daemon outlives any single client: when the client disconnects the
/// pump ends and `serve` exits, but the daemon (and its warm index) stays up for the next client —
/// which is why a dropped stdio connection no longer bricks the workspace (the old in-process stdio
/// server, whose lifetime was bound to the pipe, was the "drops and never returns" bug). HTTP-native
/// clients skip `serve` entirely and dial the daemon URL directly (see `basemind daemon ensure`).
/// Without the `comms` feature there is no daemon to relay to, so it errors with guidance.
#[allow(
    clippy::too_many_arguments,
    reason = "the CLI's serve switches: root, view, the two ids, `--lead` and its policy file"
)]
fn cmd_serve(
    root: &std::path::Path,
    view: &str,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    lead: bool,
    agents_policy: Option<&std::path::Path>,
) -> Result<()> {
    let identity = resolve_identity(root, workspace_id, group_id)?;
    if lead && !cfg!(unix) {
        anyhow::bail!(
            "`basemind serve --lead` is not supported on this platform: launching agents needs a Unix \
             process tree to contain them (ADR-0040)"
        );
    }
    // Bug #18 guard (transport-independent): a named view that was never scanned must fail fast with
    // actionable guidance instead of implying a server for an index that does not exist. The working
    // view is exempt (it auto-scans on first daemon touch).
    if view != basemind::store::VIEW_WORKING {
        let index_path = basemind::data_root::DataRoot::current()
            .workspace_cache_dir_of(&identity.workspace)
            .join(basemind::store::VIEWS_DIR)
            .join(view)
            .join(basemind::store::INDEX_FILE);
        if !index_path.exists() {
            anyhow::bail!(
                "view {view:?} has not been scanned; run `basemind scan --view {view}` first \
                 (or omit --view to serve the working view)"
            );
        }
    }
    // Client-side pre-flight: the daemon pool refuses the same roots, but failing here yields the
    // full guidance on the client's own stderr AND protects a new client talking to an older daemon.
    // The relay carries the RESOLVED root, so the daemon opens the directory this check approved
    // rather than re-deriving one from a spelling the client chose.
    let root = &guard_workspace_root(
        root,
        Some(&basemind::store::workspace_cache_dir_of(&identity.workspace)),
    )?;

    #[cfg(all(feature = "comms", any(unix, windows)))]
    {
        // No in-process fallback: relaying is the only path. If it fails the client sees a clear
        // error rather than silently degrading to a fragile pipe-bound server.
        let workspace_id = workspace_id.map(str::to_string);
        let group_id = group_id.map(str::to_string);
        #[cfg(unix)]
        let served = if lead {
            serve_relay::try_serve_lead(root, view, workspace_id, group_id, agents_policy)
        } else {
            serve_relay::try_serve_relay(root, view, workspace_id, group_id)
        };
        #[cfg(not(unix))]
        let served = {
            // `--lead` was refused above on this platform, so there is no policy to hand on.
            let _ = agents_policy;
            serve_relay::try_serve_relay(root, view, workspace_id, group_id)
        };
        served.context(
            "relay to the basemind daemon failed; run `basemind daemon ensure` to check the daemon, \
             then retry",
        )
    }
    #[cfg(not(all(feature = "comms", any(unix, windows))))]
    {
        let _ = (root, lead, agents_policy);
        anyhow::bail!(
            "`basemind serve` needs the comms daemon to host the MCP server; rebuild with \
             `--features comms` (the stdio MCP server is served by relaying to that daemon)."
        )
    }
}

#[cfg(test)]
mod log_directive_tests {
    use super::{Verbosity, default_log_directive};
    use tracing::Level;
    use tracing_subscriber::{EnvFilter, layer::SubscriberExt};

    fn enabled_by_default() -> [bool; 9] {
        let subscriber = tracing_subscriber::registry().with(EnvFilter::new(default_log_directive(Verbosity::Default)));
        tracing::subscriber::with_default(subscriber, || {
            [
                tracing::enabled!(target: "basemind::comms::daemon", Level::INFO),
                tracing::enabled!(target: "lance::dataset_events", Level::INFO),
                tracing::enabled!(target: "lancedb::table", Level::INFO),
                tracing::enabled!(target: "rmcp::service", Level::INFO),
                tracing::enabled!(target: "lance::dataset::scanner", Level::WARN),
                tracing::enabled!(target: "rmcp::service", Level::WARN),
                tracing::enabled!(target: "lsm_tree::tree", Level::INFO),
                tracing::enabled!(target: "fjall::db", Level::INFO),
                tracing::enabled!(target: "fjall::db", Level::WARN),
            ]
        })
    }

    #[test]
    fn default_verbosity_keeps_basemind_info_and_dependency_warnings_only() {
        assert_eq!(
            enabled_by_default(),
            [true, false, false, false, true, true, false, false, true]
        );
    }
}

#[cfg(test)]
mod serve_args_tests {
    use clap::Parser as _;

    use super::Cli;

    #[test]
    fn agents_policy_needs_lead() {
        let without = Cli::try_parse_from(["basemind", "serve", "--agents-policy", "/tmp/agents.toml"]);
        assert_eq!(
            without.unwrap_err().kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(Cli::try_parse_from(["basemind", "serve", "--lead", "--agents-policy", "/tmp/agents.toml"]).is_ok());
    }
}

#[cfg(test)]
mod allocator_tests {
    /// The binary's heap is mimalloc's in every shipped feature set, and the system allocator's in
    /// the leak-check build: these tests link the binary's own `#[global_allocator]`.
    #[test]
    fn installs_mimalloc_unless_built_for_leak_checking() {
        let block = Box::new([7u8; 64]);
        assert_eq!(
            basemind::allocator::owned_by_mimalloc(block.as_ptr()),
            !cfg!(feature = "system-allocator")
        );
    }
}
