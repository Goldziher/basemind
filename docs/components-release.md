# Releasing components

Engine helpers (ADR-0063) ship beside the core binary from the same GitHub release. This is the
release workflow, the trust root, and the procedure for a new or rotated signing key.

## What a release publishes

For each configured component and each triple (`aarch64-apple-darwin`,
`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`):

| Asset | Produced by | Purpose |
|---|---|---|
| `basemind-component-<name>-<version>-<triple>.tar.gz` | `alef component package` / `component sign` | The verified archive: `component.json` and the payload. |
| `basemind-component-<name>-<version>-<triple>.tar.gz.record.json` | the same | The manifest and archive digest the lock is built from. |
| `basemind-component-<name>-<version>-<triple>.tar.gz.cdx.json` | `scripts/component_sbom.py` | CycloneDX 1.5 SBOM for the archive. |
| `components.lock.json` | `alef component lock` | The lock the core embeds: name, version, target, url, size, SHA-256, signature key id. |

The core archive is then built with that lock compiled in. The embedded lock is the trust root: a
download whose digest is not in it is refused, whatever the server said. Every asset is covered by a
build-provenance attestation (`gh attestation verify <file> --repo Goldziher/basemind`).

## Release order

`publish.yaml` calls `release-components.yaml` before `release-build.yaml` when the repository
variable `COMPONENT_RELEASE` is `true`:

1. **plan** — `alef component plan` fingerprints every component for every triple (source tree,
   `Cargo.lock` subtree, protocol crate, `rustc --version`, target, profile).
2. **build** — one job per triple builds and packages `--unsigned` (no secret in the compile step),
   checks `components/budgets.toml`, and writes the SBOM.
3. **sign** — a separate job in the `release` environment holds `COMPONENT_SIGNING_KEY` and signs
   the unsigned archives (`alef component sign`), then verifies them. `cargo`/`rustc` never see the
   key: the signing job runs no build.
4. **lock** — `alef component lock` writes `components.lock.json` from the signed records and the
   configured `url_template`; `alef component verify` re-checks every archive first.
5. **core** — `release-build.yaml` downloads the `components-lock` artifact and overwrites
   `components.lock.json` in its checkout before `cargo build`, so `include_str!` embeds it. The
   checked-in bootstrap lock stays the source of truth for source builds.

`COMPONENT_RELEASE` stays unset until a rehearsal succeeds, so an ordinary release keeps shipping
the bootstrap (component-free) lock. `meta` then treats a complete release as one that also has the
component archives, their SBOMs and `components.lock.json`.

## Rehearsing

```bash
gh workflow run release-components.yaml \
  -f ref=<branch-or-sha> -f version=0.35.0 -f sign=false
```

The dry run builds, budgets and SBOMs every triple and writes an **unsigned** lock
(`alef component lock --unsigned`). It proves the matrix and the sizes but must not be embedded in
a shipped core: the runtime verifies signatures on release locks.

A signed rehearsal (`-f sign=true`) needs `secrets.COMPONENT_SIGNING_KEY` in the `release`
environment and `vars.COMPONENT_SIGNING_KEY_ID`. Rehearse on a fork's own release first.

## Size budgets

`components/budgets.toml` holds `archive_mb` (the compressed release asset) and `payload_mb` (the
executable inside it) per component. `scripts/check_component_budgets.py` runs in every build job
and refuses a component with no entry. A budget is a ceiling: raise it in the same commit that
explains the cost, after checking the core's own gate (#844) is still met.

The first measurement (`resolver-python` 0.35.0, `aarch64-apple-darwin`): 1.7 MiB archive,
4.7 MiB payload.

## Signing keys

`alef.toml` carries the trusted public keys in `[crates.component_distribution] public_keys`; two
keys are trusted at once for rotation. Fill both slots before enabling `COMPONENT_RELEASE`:

```toml
[crates.component_distribution]
url_template = "https://github.com/Goldziher/basemind/releases/download/v{version}/{artifact}"
artifact_name_template = "basemind-component-{component}-{version}-{target}.tar.gz"
public_keys = { "bm-2026-a" = "<PEM>", "bm-2027-b" = "<PEM>" }
```

### Rotation

1. Create a new Ed25519 keypair and store the private half as `COMPONENT_SIGNING_KEY` in the
   `release` environment; set `COMPONENT_SIGNING_KEY_ID` to its id (for example `bm-2027-b`).
2. Add its public half to `public_keys` in `alef.toml` beside the current key, and ship that in a
   normal core release. From then on the core trusts both keys.
3. After that core release is out, sign the next component releases with the new key
   (`COMPONENT_SIGNING_KEY_ID`), leaving the old public key in place until no supported core
   release predates step 2.
4. Remove the retired public key in a later core release. Never reuse a key id, and never publish a
   private key to a log, an artifact or a job that runs `cargo`.

## Reuse

`alef component plan` reports `reuse` for a component whose input hash matches a previous lock, and
`alef component lock --reuse <previous components.lock.json>` carries that URL, digest and
signature forward verbatim. The current pipeline builds every component on every release; wiring
the previous release's lock into the plan and the build matrix (so a reused row downloads the older
asset instead of compiling) is the next step, and needs the lock's signing key to still be trusted.
