# Deploying basemind

How to run basemind where nobody sits at a terminal: a one-shot CI job, a container image, a
long-running server. This page covers what those setups share and links the pages that own the
details: [`basemind manual environment`](environment.md) for every variable, `docs/network.md` for
the egress list and offline mode, and `docs/systemd/basemind-comms.service` for the unit.

One rule holds for all three. basemind assumes **one data home belongs to one kernel and one pid
namespace, on local disk**. The single-writer lock and the daemon registry identify a holder by
its pid (and the machine's boot id), so a data home shared between containers, or on a network
file system, is not a supported setup. Give each container its own.

## Where the data lives

| What | Default | Move it with | Notes |
|---|---|---|---|
| Index, blobs, vectors, grammars, models cache | the platform data directory (`~/.local/share/basemind` on Linux) | `BASEMIND_DATA_HOME` | Put it on a volume that survives the container if the index should; local disk, not a network share. |
| Daemon socket, lock, `daemon.log` | `comms/` under the platform data directory | `BASEMIND_COMMS_DIR` | `BASEMIND_DATA_HOME` does not move it. |

`basemind manual data` lists every directory basemind writes.

The daemon's Unix socket is `<comms dir>/g<N>/comms.sock`, and a Unix socket path cannot be
longer than 107 bytes on Linux (103 on macOS): a longer path fails at `bind`, and the daemon
refuses to start with an error that names the path. A deeply nested volume mount is the usual
cause. Point `BASEMIND_COMMS_DIR` at a short path such as `/run/basemind` (on local disk, owned
by the service user) and keep the long mount for `BASEMIND_DATA_HOME`.

## One-shot CI job

A job that scans, asks a few questions and exits needs no daemon: the CLI opens the store
itself, and `BASEMIND_NO_AUTOSPAWN=1` makes sure nothing starts one behind the job.

```sh
export BASEMIND_DATA_HOME="$CI_CACHE_DIR/basemind"
export BASEMIND_NO_AUTOSPAWN=1

basemind upgrade --plan          # bytes needed and the scan estimate; writes nothing
basemind scan
basemind code refs parse_config --json
basemind code impact src/store.rs --json
```

- **Cache the data home** between runs: restore `$BASEMIND_DATA_HOME` before the scan and save
  it after. A cached index makes the scan incremental; a newer minor release rebuilds it on its
  first scan (`basemind manual indexing`).
- **Check free space first.** `basemind upgrade --plan` prints what the scan needs; a scan that
  would not fit refuses before it starts (`BASEMIND_MIN_FREE_MB` sets the headroom).
- **`BASEMIND_NO_AUTOSPAWN` and `serve`.** With it set, a client connects to a running daemon
  and never starts one. `basemind serve` and the agent tools talk to the daemon, so under this
  variable they fail with an error naming the socket unless one is already running (start it
  with `basemind comms start`, which ignores the variable, or from your own supervisor). A job
  that only uses `scan` and the `code` and `git` commands does not need `serve`.

## Container image

A minimal image: the release binary, a non-root user, the data home on a volume.

```dockerfile
FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git \
 && rm -rf /var/lib/apt/lists/*
COPY basemind /usr/local/bin/basemind
RUN useradd --create-home --uid 10001 basemind \
 && mkdir -p /data /run/basemind \
 && chown basemind /data /run/basemind
USER basemind
ENV BASEMIND_DATA_HOME=/data \
    BASEMIND_COMMS_DIR=/run/basemind \
    BASEMIND_NO_AUTOSPAWN=1
VOLUME /data
WORKDIR /workspace
ENTRYPOINT ["basemind"]
```

- `git` is there for the history features; basemind reads the repository's own `.git`.
- Mount the repository at `/workspace` and run `docker run -v basemind-data:/data -v "$PWD":/workspace image scan`.
- **Memory limits.** The footprint gate reads the container's cgroup limit (cgroup v1 or v2) and
  uses it only when it is enforced, so run with `--memory`. `[resources] max_footprint_mb` sets
  the soft budget; `hard_footprint_percent` is the opt-in hard ceiling that cancels a running
  scan between chunks (`basemind manual indexing`).
- **Grammars and models.** Downloading them at build time, mirroring them and running offline
  (`BASEMIND_OFFLINE=1`) are covered by `docs/network.md`; they are not repeated here. Run the
  first scan, or `basemind lang install`, while the network is reachable, then copy the data
  home into the image or onto the volume.
- **Warm start.** The first query on a large repository waits for the in-memory map to build
  (`warm_ms` and `index_build_ms` in `index_status`). Scan while building the image so the index
  is on disk; the map is rebuilt from it in seconds rather than from source.

## Long-running server

Run the daemon from a service manager so it sits under the unit's memory ceiling, and make every
client connect-only. `docs/systemd/basemind-comms.service` is the unit: its header explains why
the daemon has to be started by the unit, how to install it and how to verify the ceiling is
real.

```sh
mkdir -p ~/.config/systemd/user
cp docs/systemd/basemind-comms.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now basemind-comms.service
echo 'BASEMIND_NO_AUTOSPAWN=1' > ~/.config/environment.d/50-basemind.conf
basemind comms doctor --probe
```

Several limits are laptop-sized constants, not settings. Only the last row of this table has an
override:

| Limit | Value | Changeable |
|---|---|---|
| Workspaces the daemon keeps hot | 4 | no |
| Workspaces whose read stacks stay loaded (warm) | 3 | `BASEMIND_WARM_READ_STACKS` |
| Idle time before a hosted read stack is dropped | 10 minutes | no |
| Concurrent rescans | 4 | no |
| Live daemons of a kind | 8 | `BASEMIND_MAX_DAEMONS` |

For a server that hosts many repositories, raise `BASEMIND_WARM_READ_STACKS` and give the unit
enough `MemoryMax` for that many read stacks.

- **Log.** A daemon that basemind spawns writes `daemon.log` in the comms directory
  (`basemind comms doctor` names it) and keeps it bounded itself: past 8 MiB the content is kept
  as `daemon.log.1` and the file is truncated in place, so no `logrotate` rule is needed. A
  daemon the systemd unit starts writes to its own stdout, which systemd sends to the journal
  (`journalctl --user -u basemind-comms.service`), rotated by journald.
- **Diagnosis.** `basemind comms doctor --probe` lists each live daemon, asks whether it can
  serve and prunes dead registry entries.

## Sizing

Disk. A scan is charged from the size of the source it indexes, using ratios rounded up from what a
full scan of a monorepo with about 600 MiB of source left on disk (measured 3.4x index, 2.3x
blobs, 1.35x vectors). The constants are in `crates/basemind-engine/src/disk_space.rs`:

| Part | Charged per new source byte |
|---|---|
| Index rows | 3.5x |
| Blobs | 2.5x |
| Vectors, when code is embedded (`[code_search] embed = true`) | 1.5x |
| The existing index, while a rescan rewrites it and compaction holds both copies | 1.5x of its size |

plus a fixed headroom of 512 MiB (`BASEMIND_MIN_FREE_MB`). `basemind upgrade --plan` prints the
total for a workspace.

Memory. A first scan's footprint is bounded by `[resources] max_footprint_mb` (3072 MiB for the daemon, see
`BASEMIND_DAEMON_MAX_FOOTPRINT_MB`) and its peak is printed per phase on the `phases` line of `scan`. To lower it, lower
`embed_batch_tokens`, `embed_batch_size` or `embed_threads` (`basemind manual indexing`).
