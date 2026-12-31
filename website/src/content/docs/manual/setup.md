---
title: Setup
description: "Onboarding, the MCP server, grammars, hooks, cache and admin commands."
---

This page is the same text as `basemind manual setup`, which a binary prints offline.

## Onboarding

`basemind init` writes a commented `basemind.toml` when there is none, lets you pick which
capabilities to advertise (`--with`, `--without`, or every one with `--yes`), and injects a
"prefer basemind over grep, read and git" rules block into a rules file. It is re-runnable: the
block is delimited and replaced in place. `--print` shows what it would change and writes nothing;
`--rules-target` picks the file and `--no-rules` skips it.

On a large monorepo init also inspects the tree before it writes `basemind.toml` and prints what it
found, the settings it applied and the expected file count with a rough first-scan time. It
detects:

- Bazel (`WORKSPACE`, `MODULE.bazel`, `BUILD` files) and Terraform (`*.tf`); Terraform state and
  plan files, and Terragrunt caches are added to `[scan] exclude` when present.
- Data directories: a directory of at least 50 MB in which 95% of the files are data (csv, json,
  parquet, ...) goes into `[scan] exclude`.
- Tracked directories the exclude floor drops: a committed `build/`, `out/` (applied under `--yes`
  with 10 or more files) or `vendor/` (suggested only) goes into `[scan] floor_allow`.
- Document-heavy trees: with 2000 or more documents in scope, or 500 or more making up over half
  the tree, it writes `[documents] embed = false`; keyword search over documents still works.

Interactively each change is asked about; with `--yes` only the confident ones are written and the
rest stay as commented suggestions in the `[scan]` section; without a terminal nothing is applied.

## Rolling out to a team

A repository checks in what every teammate shares; each teammate's machine keeps the rest.

| Checked in | Per user |
|---|---|
| `.claude/settings.json`: the `basemind` marketplace under `extraKnownMarketplaces` and `basemind@basemind` under `enabledPlugins`, so Claude Code offers to install the plugin | The plugin install, which fetches the matching basemind release |
| `basemind.toml`: what to scan, per-language overrides, the document tier, `[analysis] entry_points` | The environment variables of `basemind manual environment`: the cache budget (`BASEMIND_CACHE_BUDGET_MB`), the free-space headroom (`BASEMIND_MIN_FREE_MB`), the daemon caps (`BASEMIND_DAEMON_MAX_FOOTPRINT_MB`, `BASEMIND_DAEMON_MAX_SCAN_THREADS` and their siblings) and every grant |
| Optionally, the read-only tool allows that `basemind init --settings-target shared` writes to `permissions.allow` in `.claude/settings.json`; tools that write are never listed | The `.local` rules and settings files `basemind init` writes by default, which it offers to gitignore |

- The daemon is machine-global: one serves every session and every worktree of the user. It takes
  its environment from the process that started it, so a variable set later in another shell does
  not reach it. Set the variables where every session inherits them (the shell profile), close
  every session connected to the daemon, then run `basemind comms stop`; the next session, started
  from an environment that has them, starts a daemon with them. While a session is still connected
  the daemon refuses to stop (`daemon_busy`) and keeps its old environment. A session's implicit
  start drops the grants (the `ALLOW` variables); only an explicit `basemind comms start` passes
  them on.
- A repository cannot set these variables: the cache, the caps and the grants are the operator's.
- Keep the team on one minor release. A checked-in `basemind.toml` that uses a key an older release
  does not know stops loading for a teammate on that release, and a release that bumps a
  persisted format rebuilds that store on its first scan.

## The MCP server

`basemind serve` is what an MCP host launches over stdio: it ensures the daemon is up and relays
to it, so every session on a repository, and on its worktrees, shares one index. `basemind daemon ensure`
starts the daemon with its streamable-HTTP transport and prints the MCP URL, for hosts that dial
HTTP; the HTTP front-end binds only when `BASEMIND_ALLOW_HTTP` is set. `basemind statusline`
prints a one-line summary of the daemon's active workspaces for a shell prompt.

## Grammars, hooks and the cache

| Command | Job |
|---|---|
| `basemind lang list` | Installed tree-sitter grammars, whether each is pinned to a release hash, a non-default manifest, and where they live. |
| `basemind lang install` | Download the bootstrap grammars, TOML and INI, and any grammars configured for preload. |
| `basemind lang clean` | Delete the grammar cache; offline it refuses (exit 2) unless `--yes` is passed. |
| `basemind hook install` | Add a git pre-commit hook running `basemind scan --staged`; it never blocks a commit. |
| `basemind cache stats` | Disk footprint per component and process memory. |
| `basemind cache gc` | Reap the caches of deleted worktrees and their groups, then remove blobs no workspace on the machine references (`--dry-run` only counts). |
| `basemind cache clear` | Clear one component (`--component`); everything but `git-cache` needs `--yes` off a terminal. |
| `basemind models list` | The embedding presets, reranker presets, tokenizer and OCR trained data this build can download. |
| `basemind models prefetch` | Download models into the model cache ahead of use (`--embedding`, `--reranker`, `--tokenizer`, `--ocr`; no flag fetches a default configuration's). |
| `basemind upgrade --plan` | Before a format-bump rebuild: per group and workspace, what is rebuilt, the bytes freed and needed, and a scan estimate. Writes nothing. |
| `basemind index export <dest>` | Write one workspace's group index, view file map and the blobs they reference to a tar that seeds another data home: a CI job, a container image or an air-gapped install. Vectors are included by default (`--no-vectors` leaves them out); `--workspace-id` / `--group-id` export under another id. |
| `basemind index import <src>` | Read such a tar into this data home and attach it to the target root (or `--workspace-id` / `--group-id`). A format mismatch is refused naming both versions, every entry is checked against the manifest and for a path outside the archive before anything is renamed into place, `--max-bytes` bounds what is read, and vectors of another embedding model need `--no-vectors`. The first scan then reports every file unchanged. |

## Admin and reports

| Command | Job |
|---|---|
| `basemind doctor` | Check root, config, index, grammars, hook and daemon; exits 1 when a check fails. |
| `basemind admin repo` | Index health plus branch and HEAD, the same as `basemind status`. |
| `basemind admin telemetry` | What was queried and the tokens saved, over `--window`. |
| `basemind admin eval` | Score retrieval quality against a JSONL task file (`benchmarks/eval/`). |
| `basemind admin tokens` | Count tokens in stdin with the o200k tokenizer. |
| `basemind sessions` | Count basemind calls against shell searches in the local agent transcripts, subagents included, and the sessions of removed worktrees in a directory that holds this repository's live worktrees and no other repository (ADR-0049). |
| `basemind completions <shell>` | Print a shell completion script. |
| `basemind man` | Print the man page (roff). |
| `basemind manual [topic]` | Print this manual. |

## Feature builds

The release binary carries every feature. A source build picks them with Cargo features:
`code-search` for `code_search`, `documents` for `docs_search`'s semantic lane (without it the tool
answers from the keyword lane and says so), `memory` for `memory_save` and `memory_search`, `comms`
for the daemon, `basemind serve` and agent messaging; `full` enables them all. A tool whose feature
is missing still appears: `code_search` and the memory tools answer with an error naming the
feature, and `docs_search` answers the keyword page with a notice.
