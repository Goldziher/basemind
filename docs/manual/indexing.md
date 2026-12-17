# Indexing and freshness

`basemind scan` walks the repository (respecting `.gitignore`), parses code with tree-sitter,
extracts documents, and writes the result to a machine-global cache keyed by workspace: Linux
`~/.local/share/basemind/`, macOS `~/Library/Application Support/basemind/`, or
`BASEMIND_DATA_HOME`. Nothing is written into the repository. Content is stored by hash, so an
unchanged file is never extracted twice, across worktrees and repositories alike.

| Job | MCP call | CLI |
|---|---|---|
| Is there an index, and how fresh? | `index_status {}` | `basemind status` |
| Re-index files a result calls stale, or a new file | `index_rescan {"paths":["src/store.rs"]}` | `basemind rescan src/store.rs` |
| Re-index the whole tree (an empty, `degraded` or `rescan_needed` index only) | `index_rescan {}` | `basemind rescan` |
| Build the index from scratch | none | `basemind scan` |

A named rescan whose paths all match the index unchanged writes nothing: no file map, no resolution
pass, no cache generation. A pass that did change files updates only those files' degraded-resolution
reasons, not the whole corpus.

`basemind scan --json` and `basemind rescan --json` print only the response `index_rescan` gives
(the counts, `elapsed_ms`, `root` and `phases`), for a scan run here or forwarded to the daemon.
`phases` lists each scan phase (`candidates`, `extract`, `purge`, `flush`, `resolve`, `lanes`) in the order it ran with its wall time
(`millis`) and peak process footprint (`peak_bytes`, 0 when the platform gives no reading); it is absent
when the daemon ran the scan, and the human summary prints the same figures as one `phases` line. A
working-tree `scan --json` that left vectors owed adds `embeddings`: `pending_documents`,
`pending_code`, `pending_policy` and `background` (`started`, `already_running`, `disabled` or
`unavailable`), and one that handed the git-history build to the background adds a git-history object holding
`pending_commits` and `background` (`started` or `already_running`).

## Embeddings run in the background

A working-tree `basemind scan` never waits on the embedding model: it writes the code map, every
document's text and chunks and the keyword lane, then returns. The vectors it leaves owed (documents
without them, code chunks when `[code_search] embed = true`, rows a changed embed policy rebuilds)
are paid by a background pass, and the summary says so with an `embeddings: pending …` line.

- With a daemon running, the scan is forwarded to it and the daemon embeds afterwards.
- Otherwise the scan starts the hidden `embed-worker` command detached, at a lower CPU priority.
  It embeds the owed documents 32 at a time, then runs one embedding pass over the tree when code
  embedding is on, the embed policy changed or documents are left over. Its log is
  `embed-worker.log` in the workspace's cache directory.
- One worker runs per workspace; a scan that finds one running starts no other. The worker hands
  the index back to any other writer that needs it (a scan, a rescan, `basemind cache`) and
  resumes once that writer is done; it stops when `serve`, `watch` or the daemon takes the index.
- What is owed stays recorded in the index, so a worker that is killed loses nothing: the next
  `basemind scan`, a daemon or `embed-worker` run by hand in the repository (it finishes the pass
  in the foreground) continues where it stopped.
- `index_status` (`basemind status`) reports `embeddings: {done, total, eta_secs}` while vectors
  are owed, and `docs_search` answers from the keyword lane with a notice for the documents still
  without vectors. `BASEMIND_EMBED_BACKGROUND=false` stops the scan from starting the worker.
- `scan --staged` and `scan --rev` embed as they go, as `basemind rescan` does.

### What embedding costs

Embedding code (`[code_search] embed = true`) runs a general-purpose model of about 110 million
parameters on the CPU over every chunk of every embedded file, so it is the slowest part of an
index: on the order of a second of CPU per chunk of a few hundred tokens, minutes for a tree of a
few hundred files. Leave `embed` off unless you want the vector lane; the keyword lane serves
natural-language queries over the same text without a model.

Memory is bounded by the model calls in flight, not by the size of the tree:

- A file's chunks go to the model in windows of at most `[resources] embed_batch_size` chunks
  (default 32) whose padded size, the number of chunks times the longest of them, is at most
  `[resources] embed_batch_tokens` (default 4096, eight full-length chunks). The model pads every
  chunk of a call to the longest, so this, and not the chunk count, is what a call's memory follows.
- At most `[resources] embed_threads` calls run at once (auto: a quarter of the cores, at least
  two). Peak embedding memory is about that count times the cost of one window, plus the model.
- Each ONNX session keeps no retained arena and uses at most its share of the cores as threads.
- `[code_search] max_characters` sets the chunk size: smaller chunks are cheaper per call and
  cost more calls. `[code_search] embed_include` and `embed_exclude` narrow what is embedded.
- `[resources] max_footprint_mb` parks workers before an embed call while the process is over the
  ceiling.

- `[resources] embed_memory_mb` is the ceiling on resident embedding memory, the model and every
  call in flight (`0`, the default, takes the resolved `max_footprint_mb`; none when that is
  `"off"`). It is a budget, not a limit the process is killed at, and it degrades speed instead of
  failing:
  - Before the first call, `embed_batch_tokens` shrinks to what `embed_threads` concurrent calls fit
    in; when even one full-length chunk (512 tokens) per call does not fit that many, the number of
    concurrent calls drops, to one at the least. The estimate assumes about 120 KB of activations per
    padded token position for a 768-wide model (the default `balanced` preset) and about 750 MB of
    weights, so a call at the default 4096 budget costs about 0.5 GB.
  - While embedding, the process footprint is read before every window: above seven eighths of the
    ceiling the next window's budget halves (down to one chunk), below five eighths it regrows by a
    quarter toward `embed_batch_tokens`. A smaller window costs more model calls, not different
    vectors.
  - A ceiling the model alone exceeds still embeds, one chunk at a time, slowly.

The cost, stated plainly: with the defaults a scan embedding a few hundred files holds about
`embed_threads x 0.5 GB` of modelled activations plus the model (an estimate, not a measurement), and
spends about a CPU-second per chunk. Setting `embed_memory_mb` below that trades wall time for
memory: halving the budget roughly halves the activations and adds calls.

To cut peak memory further lower `embed_memory_mb`, `embed_batch_tokens` (for example 2048) or
`embed_threads`; to finish sooner on a machine with room, raise them.

## The git-history index builds in the background

A working-tree `basemind scan` does not build the git-history index from scratch before it returns:
on a deep history that walk takes minutes. When the index was never built, a build was cut off, or
the shallow clone it was built in has been deepened, the scan hands the build to the same
`embed-worker` and prints `git-history: building in the background (N commits; …)`.

- The worker builds the index before it embeds, with the same lock, priority, log and
  `BASEMIND_EMBED_BACKGROUND=false` switch. It hands the index back to a writer that needs it and
  starts the build again once that writer is done; it leaves the build to `serve`, `watch` or the
  daemon when one takes the index.
- Until the build is done the history tools (`git_log`, `git_blame` and the rest) answer from the
  live walk, as they do for any head the index does not hold. A build that is stopped or killed is
  never read: the index stays marked in progress until a build finishes, and the next one starts
  from scratch.
- `index_status` (`basemind status`) reports `git_history_build: {done, total, eta_secs}` while
  the build is owed.
- An append of the commits made since the last sync is quick and still runs before the scan
  returns, as do `basemind rescan` and a scan with `BASEMIND_EMBED_BACKGROUND=false`.

Besides the counts per language, `index_status` lists `large_files` (code files too long to read
whole) and `most_imported` (the five files most others import at runtime, absent when no import
resolver placed an edge). Its `admission` block shows how many heavy and whole-corpus calls the
server runs at once, how many run now and how many wait; a call that waits too long is answered
`server_busy` and should be retried (`basemind manual environment` sets the limits).

## Keeping it fresh

- The daemon behind `basemind serve` watches the tree and re-indexes changed files. Without a
  daemon, `basemind watch` does the same in the foreground, and `basemind hook install` adds a git
  pre-commit hook that runs `basemind scan --staged`.
- With a daemon running, `basemind scan` and `basemind rescan` are forwarded to it: the daemon is the
  only writer to the cache. A scan never starts a daemon.
- A file edited since the scan is re-read as it is now and the answer carries `stale`; a file
  deleted since the scan is an error naming `index_rescan`.
- `basemind scan --staged` indexes the git staging area and `basemind scan --rev <rev>` one
  revision, each as its own view; `--view` on a query command selects it. In a revision view
  `code_read` and `code_grep` read file content from that commit's git objects, not the working
  tree; a path that is not in the revision is an error naming it, and a blob past
  `scan.max_file_bytes` is not read.
- After a scan the git-history index is updated, or its build is handed to the background (see
  above); `--no-git-history` skips it and `--rebuild-git-history` rebuilds it after a history
  rewrite.
- `basemind scan --external-indexes` first runs the indexers configured under
  `[code_intel.external_indexes]` (see `code.md`, "Running the indexers") so the scan reads the
  indexes they write; it needs `run_indexers` in the operator's settings.

## Warm scans

A scan of an unchanged tree reads no code-chunk sidecar: each file's record carries a short stamp of what the sidecar held (its chunking settings, extract epoch and embedding model, and whether its vectors cover its chunks). The first warm scan of an index that predates the stamp reads each sidecar once to record it. A scan run after an unclean shutdown ignores the stamps and reads every sidecar header, so a torn one is found and rebuilt.

## A fresh checkout of an indexed revision

A fresh clone gives every file a new modification time, which would make a scan read and hash the
whole tree. In a git checkout the scan instead trusts the staging index: a file whose recorded git
blob id equals the checkout's, whose size and modification second match git's own record, and
whose record is not racily clean (stamped no earlier than the index file itself), is unchanged and
is not read. Untracked and modified files, and a record stamped in the same second as the index
file, take the ordinary modification-time and content-hash gate, so answers equal a from-scratch
scan.

## What an index is an index of

`index_status` (`basemind status`) reports `provenance` once a scan has finished: `revision` (the
`commit` and `tree` the pass indexed, and `dirty` when the work tree differed from the commit),
`builder` (basemind version, blob format, extract epoch, the code and document config digests and
the embedding preset), `origin` (`scanned`, or `imported` for an index taken over from an archive)
and `history`, the passes that changed the index, oldest first, at most 32. Passes over one revision
(a watcher's batches) are one step. It holds no path and no host name.

## A watcher that stopped or missed events

A watcher that died or lost events leaves an index that no longer matches the tree. `index_status`
answers `watch_degraded: true` when the watcher has exited, when directories are unwatched, or when
the daemon's janitor walk found drift: every few minutes it compares the size and mtime of a window
of indexed files with the tree, and a difference that persists 15 seconds is drift. While the watcher
has exited or drift was found, every read carries a `notice` with `state: "watch_degraded"`. A
whole-tree `index_rescan` makes the index current again and clears both; the janitor then keeps
watching for new drift.

## Large repositories: the inotify watch limit

On Linux the daemon watches each directory of each workspace with its own inotify watch, and the
kernel caps one user's watches across every process with `fs.inotify.max_user_watches`. Many
worktrees of a large repository can exhaust it: 20 worktrees of 20,000 directories each need about
400,000 watches. A directory the kernel refuses a watch is not watched, so its edits are not
indexed until a rescan. While any directory is unwatched, the daemon re-checks those subtrees every
30 seconds and re-extracts the files that changed, so edits there are indexed late rather than never;
it also retries arming them. `basemind doctor` has a `watches` row that counts the directories the
workspace needs and warns when that alone exceeds the limit.

`index_status` reports the watches the daemon holds under `watches.held`, and once the limit is hit
`watches.unwatched` (directories without a watch), `watches.limit` (the current value) and a
`watches.note`; the daemon log carries the same warning. Raise the limit and make it permanent:

```sh
sudo sysctl -w fs.inotify.max_user_watches=1048576
echo 'fs.inotify.max_user_watches=1048576' | sudo tee /etc/sysctl.d/90-basemind.conf
```

Then run `basemind comms stop` so the next call starts a daemon that watches every directory. Each
watch costs the kernel about 1 KiB, so a million watches is about 1 GiB at most. macOS and Windows
watch a tree with one recursive watch and have no such limit; `watches` is absent there.

## Indexing a tree that is not on disk

A library host can scan files that are not in a directory. `scanner::ScanSource::Custom` takes an
`Arc<dyn source_tree::SourceTree>`: `list(&CallControl)` returns each file's path and size, and
`read(&RelPath, max, &CallControl)` returns one file's bytes (or `None`), refusing a file over `max`
before reading it. `MemTreeSource` holds the files in memory; `GitTreeSource` reads one commit of a
git repository, bare or not, from the object database with no checkout; `StagedTree` reads the git
index; `WorkTreeSource` reads a checkout. The scan hashes the bytes it reads, so every source
produces the same file map for the same files.

The scan's `root` still names the workspace the index is stored under. A tree whose
`SourceTree::root` is `None` (a bare commit, an in-memory tree) has no directory on disk, so the
scan skips the workspace root guard, dependency documentation, the `status.json` sidecar and the
scan breadcrumbs; a custom scan also does not resolve imports (the resolver reads the file system),
exactly like a `--rev` scan. `ScanSource` is `#[non_exhaustive]`, so a `match` over it needs a
wildcard arm.

`Workspace::with_source_tree` binds a workspace to the tree its index was built from:
`code_read`, `code_grep` and `code_outline` then answer from that tree's bytes even when the
directory at the workspace root holds something else, as `code_read` and `code_grep` already do for
a `rev-<sha>` view.

## Keeping vectors in a host's own store

By default the engine keeps code, document and memory vectors in its own LanceDB directories. A
host can put them elsewhere with `Retrieval::backend(Arc<dyn VectorBackend>)`: `code_search`,
`docs_search`, memory search and the scan's code and document writes then go through that backend,
and the engine creates no `code-lance/`, `lance/` or `memory.lance/`. `EngineBuilder::retrieval`
installs the stack on every workspace the engine opens. `Retrieval::partition` names the vector
namespace instead of the repository group, and a backend that reports
`VectorCapabilities::host_collected` owns its deletions, so the engine's sweeps never remove a key
this process did not see die. [`../embedding.md`](../embedding.md) is the library guide; the in-memory
`MemoryBackend` and `LanceBackend` are the two implementations, and both rank the same rows the same
way for the same embedder.

## Notices

An answer given before the index is ready carries a `notice` instead of, or beside, its result:

| `state` | Meaning |
|---|---|
| `empty_index` | This workspace has no index yet: run `basemind scan`. |
| `warming_up` | An existing index is loading into memory. Retry shortly. |
| `building_index` | The first index for this workspace is being built. Retry shortly. |
| `rescanning` | A rescan is running; results are usable but may be a moment stale. |

## What a workspace root is

A root must be a git repository or a directory with a `basemind.toml` (at the root or under
`.config/`). Anything else is refused, so a host started in `/` or a home directory does not index
the whole disk; `basemind init` marks a directory you want indexed. Configuration lives in
`basemind.toml`: which files to scan, per-language overrides, the document tier and resource
ceilings.
