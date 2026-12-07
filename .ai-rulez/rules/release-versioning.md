---
type: Decision
title: Release Versioning
x-ai-rulez:
  kind: rule
  id: release-versioning
  metadata:
    priority: high
---

# Release Versioning

basemind versions are bumped across every shipped surface in lock-step. The single sanctioned bumper is
`mise run set-version X.Y.Z` (`release:sync-version` is an alias; script: `scripts/release-bump.sh`,
which also bumps every plugin manifest version in lock-step). The task runs the bump, then
`scripts/check_release_versions.py X.Y.Z`, then the plugin regeneration scripts. Never hand-edit one
surface without the others — `cargo publish` / npm / PyPI all enforce version uniqueness, so
the workflow's per-registry skip detection breaks on a partial bump.

## Surfaces (all updated by `set-version`)

`scripts/check_release_versions.py <version>` is the authoritative list (the bump script and the
publish workflow both run it); it fails on a surface that is missing or disagrees.

| Surface | Format | Notes |
|---|---|---|
| `Cargo.toml` `[package] version` | `X.Y.Z` or `X.Y.Z-rc.N` | Source of truth. |
| `crates/{basemind-engine,basemind-agents,basemind-component-protocol}/Cargo.toml` `[package] version`, and the root's requirement on each | `X.Y.Z` or `X.Y.Z-rc.N` | Published to crates.io before `basemind` (ADR-0040, ADR-0063). |
| `crates/{lsp-positions,stack-graphs,tree-sitter-graph,tree-sitter-stack-graphs}/Cargo.toml` `[package] version`, and each `version` requirement on them | `X.Y.Z` or `X.Y.Z-rc.N` | Vendored forks, published before `basemind-engine`. `basemind-engine-tower` and `basemind-engine-embed` are `publish = false` and stay `0.0.0`. |
| `npm-package/package.json` `"version"` | `X.Y.Z` or `X.Y.Z-rc.N` | Same shape as Cargo. |
| `pip-package/pyproject.toml` `version` | `X.Y.Z` or `X.Y.ZrcN` | PyPI canonical form (`basemind`, binary wrapper). |
| `pip-package/basemind/__init__.py` `__version__` | matches `pyproject.toml` | `downloader.py` builds the release URL from it. |
| `plugin/.ai-rulez/config.plugins.toml` `[plugin] version` | `X.Y.Z` or `X.Y.Z-rc.N` | Source of every generated `plugin/` manifest and the Hermes package. |
| `plugin/.hermes/package/pyproject.toml` `version` and its `__init__.py` `__version__` | `X.Y.ZrcN` (PyPI form) / Cargo form | Generated; `basemind-hermes-plugin` wheel. |
| `plugin/.hermes/**` `plugin.yaml` and `plugins/basemind/` copy | Cargo form | Generated Hermes Agent manifests. |
| `plugin/{package.json,plugin.json,gemini-extension.json,kimi.plugin.json}` and `plugin/.{claude,codex,cursor,factory}-plugin/plugin.json` `version` | `X.Y.Z` or `X.Y.Z-rc.N` | Generated per-runtime manifests. |
| `crates/basemind-engine/src/version.rs` `RELEASE_MINOR` | `u16` | Bumped only when the MINOR component changes (or major-100 carry for `1.X` and beyond). No persisted format reads it. |
| Root `package.json`, `opencode-plugin/package.json`, `kimi.plugin.json`, `gemini-extension.json`, `.{claude,codex,cursor}-plugin/plugin.json`, `.claude-plugin/marketplace.json` `plugins[0]` | `X.Y.Z` or `X.Y.Z-rc.N` | Workspace marker, `basemind-opencode`, and the per-runtime manifests and listings. |

## Bump cadence

- **Patch** (`0.1.0` → `0.1.1`): blob + index format MUST stay compatible. `RELEASE_MINOR`
  unchanged. `release:sync-version` enforces this — it only edits `RELEASE_MINOR` if the minor
  component actually changed.
- **Minor** (`0.1.x` → `0.2.0`): `RELEASE_MINOR` bumps by 1. Only the stores whose format constant
  (`BLOB_FORMAT`, `INDEX_FORMAT`, `GIT_CACHE_FORMAT`, `GIT_HISTORY_FORMAT`) moved in that release
  are rebuilt on next scan; mention any rebuild in the CHANGELOG `## [0.X.0]` heading.
- **Major** (`0.X.y` → `1.0.0`): `RELEASE_MINOR` jumps to `100`. After 1.0, the formula is
  `major * 100 + minor`. Encode this carefully — the `release:sync-version` script already does the
  arithmetic.
- **RC** (`X.Y.Z-rc.N`): npm tag `beta`; PyPI form `X.Y.ZrcN` (converted in `release:sync-version`
  and `publish.yaml`'s meta job); Cargo keeps the original form.

## Tag → workflow

Tags MUST be `v<version>` (e.g. `v0.1.0`, `v0.1.0-rc.1`). The publish workflow
(`.github/workflows/publish.yaml`) is gated on the `v[0-9]+.*` pattern and reads the version
back from the tag. `workflow_dispatch` accepts a manual tag input for re-runs.

## Release order (ADR-0046)

The marketplaces serve `./plugin` from `main`, so the release commit reaches `main` only after its
release is public. Nothing else lands on `main` while a release is in flight.

1. On branch `release/vX.Y.Z` cut from `main`: `mise run set-version X.Y.Z`, remove the
   unreleased-surface marker (`unreleased-surface.toml` under `.github/`), move the changelog's
   `[Unreleased]` entries under the version. Commit and push the branch, never `main`.
2. Run `ci.yaml` and `hardening.yaml` on `release/vX.Y.Z` via `gh workflow run ... --ref`; wait for
   both to go green, the harden harness included.
3. Tag that commit `vX.Y.Z` and push the tag.
4. `publish.yaml` publishes, then `advance_main` fast-forwards `main` to the tag and dispatches `ci`.
   If `main` moved, that job fails: merge the tag into `main` by hand.

A crate `publish_crates` pushes for the first time cannot use trusted publishing: crates.io creates a
crate only from a token-authenticated publish. Before tagging, publish its first version by hand
(`cargo publish -p <crate>` with an API token), then add `publish.yaml` as its trusted publisher.
`meta` refuses a release while any such crate is missing.

Nothing publishes until `ci_gate` has seen, on the tagged commit, a green `ci` run (every test leg),
a scheduled or dispatched `ci` run whose harden harness, ignored tests and release build all
succeeded, and a green scheduled or dispatched `hardening` run (ADR-0027 rule 5). `meta` then checks
every version surface, refuses a Git dependency, a vendored crate that differs from or is missing on
crates.io, and the unreleased-surface marker, and skips versions already published, so a re-run of
the same tag publishes only what is missing. Every archive is built and run on a clean runner
(`.github/workflows/release-build.yaml`) before upload.

## Unreleased plugin surface

The plugin manifests pin the last release and the marketplaces serve `./plugin` from the default
branch, so plugin content on `main` runs against the pinned binary. When `main` names tools that
binary lacks, the unreleased-surface marker (`unreleased-surface.toml` under `.github/`) must say so
with `pinned_version`, `since`, `review_by` and `reason` (ADR-0035). `tests/plugin_tool_skew.rs`
then reports every unserved name instead of failing, fails once `review_by` has passed, and fails
when the marker is stale. The release commit removes the marker; `publish.yaml` refuses to release
while it exists.
