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

`alef.toml` carries the trusted public keys under `[crates.component_distribution.public_keys]`,
keyed by key id; two keys are trusted at once so a rotation never strands a core that predates the
new key. The current key is `bm-2026-a`, generated 2026-12-11 (Ed25519); its private half is the
`COMPONENT_SIGNING_KEY` environment secret and `COMPONENT_SIGNING_KEY_ID` names it. Add the next
key beside it before it is used, and remove a retired key only in a core release that follows the
last one trusting it:

```toml
[crates.component_distribution.public_keys]
"bm-2026-a" = """
-----BEGIN PUBLIC KEY-----
<pem>
-----END PUBLIC KEY-----
"""
"bm-2027-b" = """..."""   # the next key, added before it signs anything
```

The private half exists only as the environment secret: it is imported into the `release`
environment's signing job, which runs no build, and no workflow step passes it to `cargo`, `rustc`
or a container. The `build` job asserts it is unset, so a future edit that leaked the environment
into the build fails the run instead of exposing the key.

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

A component whose inputs did not change is not rebuilt. The pipeline runs through alef's plan
throughout:

1. **plan** is a three-host matrix — Linux, macOS and Windows — because alef refuses a plan made on
   one host for Apple or MSVC targets. Each job plans its own targets with
   `--previous-lock <previous components.lock.json>` when a previous run is named, and uploads its
   `component-plan-<host>` artifact. A row is `reuse` when its fingerprint and identity match an
   entry in that lock, apart from the version.
2. **build** downloads its host's plan and runs `component build --plan` and
   `component package --plan`. A `reuse` row builds and packages nothing; the record that
   `component package --plan` writes is what records the fingerprint as the lock's `input_hash`, so
   the next release can match it. Budget and SBOM steps run only when a record exists.
3. **sign** signs what was built; a run that reuses every component has nothing to sign and says so.
4. **lock** merges the three plans and runs `component lock --reuse <previous> --plan <merged>`,
   which carries each reused entry's URL, digest and signature forward verbatim.

To rehearse reuse, pass the previous run's id to `previous_lock_run`; leaving it empty builds
everything and records the fingerprints for the next run. A lock produced without `--plan` records
no `input_hash`, so the first release that uses this flow is the baseline everything after it can
reuse. A reused entry keeps its original URL and signature, so its signing key must still be among
the trusted `public_keys` — that is exactly what the two-key rotation window in the section above
buys.
