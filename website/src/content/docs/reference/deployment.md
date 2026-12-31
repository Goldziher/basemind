---
title: Deployment
description: "Running basemind in a CI job, a container image or a long-running server: data home, comms directory, caps and sizing."
---

This page is the same text as `basemind manual deploy`, which a binary prints offline.

basemind is built for a developer machine: a per-user daemon, a data home under the user's home
directory and caps sized for a laptop. This page says what changes in a CI job, a container image
and a long-running server. It points to `basemind manual environment` for every variable,
`docs/network.md` for the outbound hosts and offline mode, and `docs/systemd/basemind-comms.service`
for the service unit, and does not repeat them.

Three facts decide most of it:

- The one-shot CLI (`basemind scan`, `basemind code find`, `basemind git log`) opens the index
  itself. A scan never starts a daemon. Only `basemind serve`, the agent-messaging commands and
  `basemind comms start` do.
- Everything lives under two directories, the data home (`BASEMIND_DATA_HOME`) and the comms
  directory (`BASEMIND_COMMS_DIR`). Setting the first does not move the second
  (`basemind manual data`).
- A workspace's cache is keyed by the canonical path of its checkout. The same sources at another
  path build another workspace; only the content-addressed blobs are reused.

## A one-shot CI job

Scan, query through the CLI, exit. No daemon runs, so nothing needs a socket path or a service.

```sh
export BASEMIND_DATA_HOME="$RUNNER_TEMP/basemind-data"   # the directory your CI caches
export BASEMIND_NO_AUTOSPAWN=1                            # a stray command cannot start a daemon

basemind upgrade --plan                      # optional: what a scan after a format bump rebuilds and needs
basemind scan --root "$PWD"
basemind status --root "$PWD" --json
basemind code symbols ExampleService --root "$PWD" --limit 10 --json
```

- `BASEMIND_NO_AUTOSPAWN=1` is a guard: a command that would start a daemon fails with an error
  naming the variable instead. `basemind serve` is one of them, so do not set the variable in a
  job that runs `serve` without a daemon you started.
- Check the exit status before reading stdout (`basemind manual exit-codes`); `--json` stdout holds
  only the answer (`basemind manual cli`).
- Cache the data home between runs: restore it before the scan and save it after. Keep the
  checkout path the same on every run, or the workspace is built again from the shared blobs. A
  release that bumps a persisted format rebuilds that store on its first scan (`basemind manual setup`),
  so put the binary's version in the cache key. `basemind upgrade --plan` prints, per workspace, what the installed
  binary would rebuild, the bytes freed and needed, and a scan estimate; it writes nothing
  (`docs/UPGRADING.md`).
- A scan refuses to start when the volume has less free space than its estimate plus
  `BASEMIND_MIN_FREE_MB` (default 512). The estimate is in [Sizing](#sizing). `BASEMIND_CACHE_BUDGET_MB`
  bounds the cache by eviction; `basemind cache stats` shows what it holds.
- With `BASEMIND_OFFLINE=1`, grammars and models are never downloaded. Set `preload = true` in the
  checkout's `[languages.<name>]` configuration for any additional grammars it needs offline, then
  run `basemind lang install` on a connected machine. See `docs/network.md` ("Offline mode") for
  preparing and copying the caches.

## A container image

Run one data home per container, on local disk, as a non-root user. A minimal image on the release
archive, which holds the binary with a `lib/` directory beside it (`scripts/package-release.sh`):

```dockerfile
ARG BASE_IMAGE=debian:bookworm-slim
FROM ${BASE_IMAGE}

ARG VERSION
ARG ARCHIVE_URL=https://github.com/Goldziher/basemind/releases/download/v${VERSION}/basemind-x86_64-unknown-linux-gnu.tar.gz
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && mkdir -p /opt/basemind \
 && curl -fsSL "${ARCHIVE_URL}" \
  | tar -xz -C /opt/basemind \
 && ln -s /opt/basemind/basemind /usr/local/bin/basemind

RUN useradd --create-home --uid 10001 basemind \
 && mkdir -p /data /run/basemind \
 && chown basemind /data /run/basemind
USER basemind

ENV BASEMIND_DATA_HOME=/data \
    BASEMIND_COMMS_DIR=/run/basemind
VOLUME /data
```

- **Build arguments.** `VERSION` picks the release. `ARCHIVE_URL` replaces the whole download
  address, for an archive you host yourself or built locally, and `BASE_IMAGE` the base: a binary
  built on a newer system than the default base needs a base with at least that C library.
  `tests/deploy_manual_container_smoke.sh` builds this Dockerfile with both, scans a repository in
  the image as the non-root user and runs a query, on the Linux leg of CI.
- **The data home** is a volume, so the index survives the container. It must be a local disk of
  this container: the lock and the daemon registry assume one kernel and one pid namespace, so
  one data home belongs to one container. Sharing a volume between containers is not a supported
  setup (see [Supported setup](#supported-setup) for what goes wrong).
- **The comms directory** is set separately because `BASEMIND_DATA_HOME` does not move it. It holds
  the daemon's socket, so it must be short: the socket is `<comms dir>/g1/comms.sock`, and the
  kernel binds at most 107 bytes of path on Linux (103 on macOS), which leaves 93 bytes (89) for the
  directory. A longer path is refused before a daemon is started, and the error names the path and
  the limit. The directory is owner-only (mode 0700). It does not need to survive the container.
- **Memory limits.** The memory gate reads the container's cgroup (v1 or v2) and treats a limit as
  real only when one is enforced: a `memory.max` or `memory.limit_in_bytes` below the host's RAM.
  Set one with `docker run --memory`. A plain `docker run` has none, and the gate then measures the
  process against the machine's RAM. With `[resources] max_footprint_mb` on `auto` the ceiling is 75%
  of an enforced limit or 25% of the machine's RAM, never under 2 GiB (`docs/ARCHITECTURE.md`,
  "Resource governance"). The gate is best-effort: it slows a scan down and never fails it, so the
  container limit stays the hard wall.
- **Downloads.** Grammars and models are fetched on first use into the data home and the Hugging
  Face cache. To bake them into an image, or to run with no network, follow `docs/network.md`
  ("Offline mode"); `BASEMIND_OFFLINE=1` makes a missing one an error that names it.
- **Pre-building the index.** A first query on a large repository waits for its map to build.
  `basemind scan --root <checkout>` at image build time, with the data home inside the image (not on
  a `VOLUME` that a run mounts over it), leaves the index ready. It is keyed by the checkout's path
  and tied to the minor release of the binary that built it, so build it with the binary the image
  runs, at the path the container uses.

## A long-running server

Run the daemon under a service manager, so the unit owns its memory limit, and make every client
connect-only. `docs/systemd/basemind-comms.service` is that unit; its header explains why the
daemon must be started by the unit (a detached daemon stays in its parent's cgroup) and how to
install it and verify the ceiling.

```sh
export BASEMIND_NO_AUTOSPAWN=1       # clients connect to the unit's daemon, never start another
export BASEMIND_COMMS_DIR=/run/basemind
basemind comms doctor --probe        # lists live daemons and asks each whether it can serve
```

- **Environment.** The daemon takes its environment from the process that started it. Set
  `BASEMIND_COMMS_DIR` and `BASEMIND_DATA_HOME` in the unit and in every client, or they disagree
  about where the socket is. After an edit run `basemind comms stop`; it refuses while a session is
  connected (`daemon_busy`).

- **Idle exit.** A daemon exits after `BASEMIND_COMMS_IDLE_REAP_SECS` (default 600) without a
  client, and one nothing ever connected to exits after `BASEMIND_COMMS_BOOTSTRAP_SECS` (120). The
  unit raises both so the service manager owns the lifecycle.

- **The caps.** What a daemon holds in memory is bounded by:

  | Setting | Value | Change it |
  |---|---|---|
  | Hot workspaces (an open index each) | 4, evicted least recently used; idle entries dropped after 15 minutes | No: a constant (`DEFAULT_HOT_CAP`, `WORKSPACE_HOT_TTL`) |
  | Warm read stacks | 3 | `BASEMIND_WARM_READ_STACKS` |
  | A read stack idle after its last session | dropped after 10 minutes | No: a constant |
  | Concurrent rescans | 4 | No: `PoolConfig::scan_slots` (`DEFAULT_SCAN_SLOTS`) |
  | Concurrent read-stack builds | 1–3, from the core count | No: `PoolConfig::build_slots` (`build_slots_for`) |
  | Daemon idle exit | 10 minutes | `BASEMIND_COMMS_IDLE_REAP_SECS` |
  | Heavy and whole-corpus calls at once, and the wait before `server_busy` | from the core count; 2000 ms | `BASEMIND_DAEMON_HEAVY_CONCURRENCY`, `BASEMIND_DAEMON_MEDIUM_CONCURRENCY`, `BASEMIND_DAEMON_QUEUE_WAIT_MS` |
  | A workspace's `[resources]` and `[scan]` values | clamped to the daemon's ceilings | `BASEMIND_DAEMON_MAX_*` |

  The constants are machine-global and deliberately not configuration keys: the daemon builds them
  before any workspace is known (`docs/ARCHITECTURE.md`, "Resource governance"). On a large host
  the daemon's ceilings are the knob to raise. `index_status` reports the admission counters.
  The scan and build slots are process-wide and the first pool built fixes them; a second pool in
  the same process runs under the first pool's counts, so give the bound to the first pool or use
  a second process.

- **Logs.** The daemon appends stdout and stderr to `daemon.log` in the comms generation directory
  (`<comms dir>/g1/`), rotates it to `daemon.log.1` past 8 MiB when it spawns and trims it in place
  while it runs, so no external rotation is needed. `basemind comms doctor` prints the path.

- **Inotify.** On Linux each watched directory takes an inotify watch; see the limit and how to
  raise it in `basemind manual indexing`.

## Sizing

The scan's free-space check charges a first scan, or the first after a release that bumps a format, for what it
writes, per byte of source it extracts (`crates/basemind-engine/src/disk_space.rs`):

| Part | Charged per source byte | Measured on a monorepo of about 600 MiB of source |
|---|---|---|
| Index | 3.5x (`INDEX_PER_SOURCE`) | 3.4x |
| Blobs | 2.5x (`BLOBS_PER_SOURCE`) | 2.3x |
| Vectors, when code is embedded | 1.5x (`VECTORS_PER_SOURCE`) | 1.35x |

An existing index counts 1.5 times (`INDEX_REWRITE`), because a rescan rewrites it while compaction
holds both copies, and `BASEMIND_MIN_FREE_MB` (512) comes on top. For 600 MiB of source with code
embedding off, a first scan needs 600 x (3.5 + 2.5) + 512 = 4112 MiB free; with it on, 5012 MiB.
Vectors cost this only with `[code_search] embed = true`. Plan the volume for the data home with
those figures, then the cache budget (`BASEMIND_CACHE_BUDGET_MB`, default the smaller of 20 GiB and
half of the cache size plus free space) on top.

Memory is bounded by settings, not by tree size:

- `[resources] scan_threads`, `embed_threads`, `embed_batch_size` and `embed_batch_tokens` cap the
  scan and embedding pools and the size of one model call (`basemind manual indexing`, "What
  embedding costs").
- `[resources] max_footprint_mb` is the best-effort ceiling above; `max_concurrent_documents` caps
  document extraction.
- `max_map_cache_mb` bounds the decoded-outline cache; a daemon shares one cache across its
  workspaces under `BASEMIND_DAEMON_MAX_MAP_CACHE_MB` (default 1024).
- A daemon clamps each workspace's `[resources]` to `BASEMIND_DAEMON_MAX_*`; the footprint ceiling is
  at most `BASEMIND_DAEMON_MAX_FOOTPRINT_MB` (default 3072).

A first scan's peak memory depends on the repository and the settings above. `basemind scan --json`
reports each phase's peak footprint under `phases` (`peak_bytes`), and `basemind cache stats` the
process memory: measure on your repository, with the limit you will run under.

## Supported setup

One data home belongs to one container or one host user, on that machine's local disk. That is the
supported topology: every process sharing the data home runs on the same machine, in the same pid
namespace.

A daemon or lock record names the machine and the pid namespace that wrote it: the machine id is
`/etc/machine-id` on Linux, the platform UUID on macOS, the `MachineGuid` on Windows, else a UUID
stored under the data home; the namespace is the inode of `/proc/self/ns/pid`. A record written on
another host or in another pid namespace is **foreign**, never dead:

- `comms doctor` lists it and says the record came from another host or pid namespace, so this
  process cannot see or stop it.
- The daemon ceiling counts it.
- `comms stop` and `comms stop --all` leave it alone and say why unless the daemon is reachable. A
  Unix socket at `<comms dir>/g1/comms.sock` is not scoped to a network namespace, so a daemon
  sharing the comms directory on the same kernel is asked to stop before `comms stop` refuses.
- The daemon's single-writer lock refuses to take over a foreign `daemon.pid` in the comms
  directory it guards, even when that lock file reads free here, so a second writer cannot start on
  a comms directory another container owns.

A record written by an older release names no machine. It is judged by its pid namespace and pid,
as before, and never assumed foreign. Sharing a volume between containers on one kernel is
therefore no longer misread as a dead daemon. It is still not a supported way to run one daemon per
container: only one daemon owns a comms directory, and another container's clients reach it only
while the directory, and so the socket, is mounted there too. Containers on different hosts
sharing a network volume remain unsupported: a file lock that is not shared across hosts excludes
nobody.

A foreign record is left for a reader in its own namespace and machine to judge, so a container
that was killed without deregistering leaves one behind. `basemind comms stop` stops a daemon that
is still running; it does not clear a record left by one that already exited. Run `basemind comms
doctor` in a container of that namespace, which reaps a record whose process is gone, or, after
confirming the owning process has exited, delete its `daemon.pid` and `<data home>/daemons/g<N>/`
record. Until then the single-writer lock refuses a new daemon there, by design.
