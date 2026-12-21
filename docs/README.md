# basemind documentation

The published site, [basemind.ai](https://basemind.ai), is built from `website/`. The files below are
the repository's long-form documents; the offline manual is compiled into the binary (`basemind
manual <topic>`, sources in [`manual/`](manual/index.md)) and mirrored on the site.

## Guides and specifications

| Document | Read it for |
|---|---|
| [ARCHITECTURE.md](ARCHITECTURE.md) | How the scanner, the index, the daemon and the MCP surface fit together. |
| [embedding.md](embedding.md) | Using `basemind-engine` from your own Rust program: the supported surface, identity and the write lock. |
| [mcp-tools.md](mcp-tools.md) | What each MCP verb tool takes and answers. |
| [comms-v2.md](comms-v2.md) | The normative specification of agent messaging. |
| [components-conformance.md](components-conformance.md) | The contract every component binary is checked against. |
| [components-release.md](components-release.md) | How components are built, signed, locked and released. |
| [size-baseline.md](size-baseline.md) | The measurements the component split is sized against and the gate built from them. |
| [network.md](network.md) | Every outbound host, what triggers each fetch, and how to redirect or disable it. |
| [UPGRADING.md](UPGRADING.md) | What happens to an existing index on upgrade, and what is cleaned up. |
| [hardening.md](hardening.md) | The pre-release scripts that prove a build has no leaks and that every tool works. |
| [layered-index-design.md](layered-index-design.md) | Historical design of the shared base index and worktree overlays, kept for the ADR that links it. |

## Manual

The [manual index](manual/index.md) lists every topic: code, resolution, components, git, documents, memory,
agents, indexing, paging, tool call budgets, the CLI, setup, data, exit codes, environment variables,
deployment, tracing, profiling, trace files, worktree seeding, observability and troubleshooting.

## Other directories

| Path | Holds |
|---|---|
| [adr/](adr/) | Architecture decision records. |
| [release-notes/](release-notes/) | Notes of each release. |
| [spikes/](spikes/) | Desk evaluations behind design decisions. |
| [systemd/](systemd/) | The service unit of the comms daemon. |
| [demos/](demos/), [media/](media/) | Images and recordings used by the README and the site. |

The site's pages that mirror these files are listed in [website/README.md](../website/README.md).
