---
status: accepted
date: 2026-12-07
---

# ADR-0063: Components are alef helpers, built and verified out of process

- **Deciders:** the repository owner
- **Related:** epic #843 (component architecture); #844–#853 (its work items); #797 (embedded
  resolver engines), #765 (ty), #795 (sqlparser); ADR-0016 (base index), ADR-0024 (daemon and
  process model), ADR-0025 (index schema policy), ADR-0039 (engine crate)

## Context

basemind ships one binary that links every engine it has. The `full` release binary was 290.2 MB on
`aarch64-apple-darwin` after the 0.34 feature cut, with a 122.0 MB `__text` section; ld64 cannot
branch past ±128 MB, which already forced `opt-level = "s"` on every dependency. The resolver
engines planned under #797 cannot be added on top: rust-analyzer adds ~8.9 MB of `__text` and 1–7 GB
of RSS, mago's typed spike 16.6 MB, and ty 0.0.23 compiles only against `salsa = 0.28.5` while
rust-analyzer needs `^0.28.6`, versions that cannot share one Cargo graph.

`xberg-io/alef` already provides the mechanism such a split needs, and polylint uses it in
production: a C-ABI and a generated contract surface (`alef-component-abi`), a runtime
(`alef-component-runtime`) with a content-addressed cache, a lock and a download manager, a framed
stdio transport with deadlines, respawn and session replay, and a packaging, signing and locking
pipeline. Its producer crates are generated from a Rust trait chosen in `alef.toml`.

Epic #843 asks whether basemind adopts alef's runtime and packager or owns a thin implementation.
The deciding questions named there are session replay, batching limits, the frame cap, Windows
support and core size.

## Decision

**basemind adopts alef as its component runtime and packager, and every engine component is an
out-of-process stdio helper.**

1. **Pin one alef release, for its Rust API.** `alef-component-abi` and
   `alef-component-runtime` carry the same exact requirement, currently `0.134.17`, recorded with a
   `// ~keep` comment in `Cargo.toml`. The ABI itself already has a load-time range
   (`ABI_MAJOR_V1`/`ABI_MINOR_V1` plus the contract hash): a newer host loads an older component and
   an older host refuses a newer one. The exact pin exists because alef's policy (alef ADR-0015)
   keeps the runtime's Rust API and the non-`repr(C)` parts of the ABI unstable through 0.x and asks
   every host that embeds the runtime to pin both crates exactly. It lifts at alef 1.0, not at an ABI
   range. Alef's producer template applies the same exact pin (`alef-component-abi = "=0.134.17"`),
   so a producer cannot float either.
2. **The process boundary is the only mode for heavy engines.** Components are helpers that speak
   protocol 2 over stdio (binary frames, pipelined up to their declared `max_in_flight`). In-process
   dylibs stay available to alef's other hosts but basemind does not use them: the daemon is
   long-lived, the engines carry native C libraries in the crash path, and a resident rust-analyzer
   would hold gigabytes inside the daemon.
3. **Contract, codegen and the sidecar SDK are split.** The trait, request vocabulary and wire DTOs
   live in a new `basemind-component-protocol` crate, with a JSON Schema for non-Rust implementers;
   `alef.toml` names the trait by `trait_path`. Because basemind's components are **executable
   sidecars**, `alef generate` emits no producer crate (that codegen is for Rust cdylib producers),
   so the sidecar SDK is basemind's, built on alef's stdio frame helpers. The SDK has three parts:
   the protocol-1 JSON describe handshake alef validates against the verified `component.json`
   before any binary frame (it must serve `protocol_version: 2`, `max_in_flight`, the ABI version,
   `component_id`, `component_version` and a `feature_set_hash` that matches the installed manifest
   field for field, read from that manifest beside the executable), the protocol-2 frame loop with
   decode and dispatch, and Configure replay after a restart. Alef owns the host side: manager, download, cache, verification,
   spawn, restart, packaging and signing. A gap found in alef is fixed upstream, not worked around
   here.
4. **Transport is request/response only.** Alef's spawn handshake is a separate, protocol-1 JSON
   `describe` exchange whose descriptor it validates against the manifest; it cannot carry engine
   metadata. On top of that, the protocol-2 frames are calls and responses only: a sidecar must
   never send a call frame, and there is no notification or cancel channel. basemind's contract
   rides as one opaque payload per call: `invoke_bytes("describe", [])` answers basemind's own
   engine metadata, and `invoke_bytes("call", pack_call(header, body))` carries a 4-byte header
   length, the MessagePack request and the raw file body. Every message is a named MessagePack map,
   so the published JSON Schema is the wire a non-Rust implementer writes; the field names cost
   little beside a body of megabytes. This deliberately supersedes #843's positional hot-message
   rule: the published schema is the interface a non-Rust implementer implements, and every message
   without a file body is small, so the field names are affordable; a later message large enough to
   need positional encoding is a protocol bump. Progress is reported in the batch response, not
   streamed.
   Cancellation is killing the helper within its restart budget. A deadline abandons the id and
   holds its `max_in_flight` slot until the response arrives, so with one slot a timeout necessarily
   kills the child. True streaming and cancel have no alef API; they need an upstream alef issue, not
   an emulation here.
5. **The trust root is the embedded lock, verified as signed.** `components.lock.json` is generated
   by `alef component lock`, embedded in the core with `include_str!`, and verified before unpacking.
   Release builds construct the manager with `SignaturePolicy::Require` (alef's default is
   `AllowUnsigned`); a digest-only lock is a development lock and is never shipped. A bundle's lock
   is a different case: alef builds its cache with `TrustPolicy::EmbeddedKeys` from **that lock's**
   keys (`ComponentManager::from_lock_with_signature_policy`), so a bundle would vouch for itself.
   #849 therefore verifies a newer-lock bundle against the core's embedded keys through alef's
   `ArtifactCache` (the path a read-only component store already needs), or asks alef for a manager
   that accepts the trusted set; the ADR does not assume a setter exists. Signing runs in a
   separate job with no toolchain (alef's two-stage release), and two public keys are trusted at
   once for rotation.
6. **Artifacts and release metadata are two layers.** alef's archive is a flat gzip of at most three
   entries — `component.json`, an optional signature and one library — not the `component.toml` plus
   `tar.zst` plus `lib/`, `LICENSES/` and SBOM layout that #849/#851 sketch; alef's manifest cannot
   express `kind`, a core range, `max_in_flight`, memory hints or licences. basemind therefore
   publishes what alef does not model as companion release assets beside each artifact
   (`components-index.json`, `sha256sums.txt`, SBOMs and provenance), and the per-component
   `component.toml` fields become that companion index's schema; #843/#851 decide its exact shape.
   Native libraries a helper needs at `dlopen` time do not fit the archive either, so a component
   **statically links** them into its executable wherever the toolchain allows (Tesseract,
   leptonica and ONNX Runtime can be static). A dylib that cannot be static is placed by basemind in
   a `lib/` directory beside the verified executable in that component's cache directory, and its
   digest is embedded in the core in `component_assets.lock.json`, generated beside
   `components.lock.json` at release and `include_str!`ed. The companion index is informational: it
   arrives over the same mirror channel as the dylib, so it cannot be the hash's authority. If
   alef's cache cannot expose a writable, verified directory beside the executable, that placement
   goes upstream.
   **Data components** (`grammars`, `model-*`, `tessdata-*`) are basemind assets from the start:
   alef's manifest always names a contract and a library, so it cannot carry them.
7. **Versioning stays basemind's, with alef's content address.** Alef carries a plain `version` and
   an `input_hash` planning hint that is not signed. basemind keeps the release version lock-step
   with the core, records the supported core range and the content hash in the companion index, and
   uses alef's artifact SHA-256 and manifest hash as the runtime cache key. The
   `<core>+c<input hash>` spelling is a release-wrapper convention where alef's manifest accepts it,
   not a field alef understands.
8. **The deciding questions, answered from alef 0.134.17:**
   - *Session replay:* alef's `SidecarPolicy` replays the host's session setup after every spawn and
     respawn, within a restart budget and with a restart event, which meets #843's requirement
     (alef ADR-0024).
   - *Batching limits:* the protocol's payload cap is 16 MiB, above the 8 MiB batch #843 specifies;
     `max_in_flight` pipelines calls; deadline semantics are those of point 4.
   - *Frame cap:* 16 MiB payload and 65,536-byte header, with a violation killing the child and
     failing in-flight calls rather than being partially read.
   - *Windows:* alef's component targets are the four release triples —
     `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin` and
     `x86_64-pc-windows-msvc` — exactly basemind's release matrix; Intel macOS was dropped in alef
     0.134.0. `target::host_target()` selects the entry, and every sidecar starts with a cleared
     environment plus an allowlist on every platform, keeping the system variables Windows needs.
   - *Core size:* the core links only the runtime and ABI, not wasmtime or a second allocator; #844
     measures the resulting core with a per-feature attribution and gates it in CI.
9. **Fallback is the default; `on_missing = "fail"` is the CI opt-in.** A missing, failed,
   out-of-budget or incompatible component falls back to the built-in engine, carries a `notice`
   naming `basemind component install <name>`, and stamps the fallback engine's tag. The epic's
   `on_missing = "fail"` turns that into a scan error for CI that must not silently lose precision.
   This diverges deliberately from polylint, whose default is to exit 2 when a required engine
   component is missing: basemind's agent-facing queries must still answer, while a CI can opt into
   failing. `full` source builds keep linking the engines that share the root lockfile, so parity
   tests can compare both modes; helper-only engines have one mode.
10. **Download and offline follow the existing rules.** Only the core downloads, from the release
    host or `BASEMIND_RELEASE_BASE_URL`, over HTTPS (alef's lock accepts `https://` and `file://`, so
    a plain-HTTP loopback base has no path unless alef adds one — an upstream gap, not a basemind
    bypass). `BASEMIND_OFFLINE=1` maps to `ComponentManager::offline(true)`, so a missing artifact is
    the fallback plus a notice. Alef is MIT, the same as basemind; its notices join
    `ATTRIBUTIONS.md`.

## Consequences

- The core can shrink to the tree-sitter runtime, gix, fjall, oxc, rmcp, tokio and the supervisor,
  far below the arm64 link cliff, and new engines no longer have to share its lockfile, allocator or
  memory.
- ty and rust-analyzer stop competing for one salsa version: each lives in its own component
  workspace, and `resolver-python`'s forced `=0.28.5` pin is confined there.
- A crash in Tesseract, ONNX Runtime or a helper's resolver takes down one batch, not the daemon;
  the helper restarts within its budget and the stage degrades with a recorded reason.
- Releases gain a component build matrix, a signing job and a lock to embed. Content-addressed
  reuse keeps an unchanged component from being rebuilt or re-downloaded.
- Two execution modes (bundled for `full`, helper for releases) can drift; the parity suite and the
  single `<component>@<version>` engine tag are the guard.
- The exact alef pin is a real constraint: the host and the runtime move together, and an upgrade
  is a dependency bump plus a lock regeneration, not a free update.
- alef's artifact is one flat library archive, so the release workflow keeps two layers: alef's
  signed archive and lock, and basemind's companion index, sums, SBOMs and data components. That is
  more release machinery than either layer alone, and #851 must keep them consistent.
- Follow-ups: #844 (size baseline and gate), #846 (protocol crate, the SDK and its sidecar
  payload), #847 (engine traits), #848 (host and supervisor), #849 (lock, download and cache),
  #850 (CLI, config, notices), #851 (release pipeline), #852 (conformance and parity), #853
  (`resolver-python`). Phase 4 (read-only stores, offline bundles, optional OS hardening) is
  basemind work on top of alef's cache and `url_override`, as polylint's ADR-0095 found.

## Alternatives considered

- **A thin basemind-owned runtime and packager** — rejected: it would re-implement a maintained
  stdio transport, respawn and session replay, a content-addressed cache, signature verification and
  a lock, plus a Windows-tested launcher, for no gain over adopting one; basemind already writes the
  sidecar SDK either way.
- **In-process dylib components, as polylint first shipped** — rejected: the daemon is long-lived,
  engines carry native C libraries, and a resident analysis host would share the daemon's heap and
  address space. polylint added process isolation after a native crash; basemind starts there.
- **WASM components** — rejected: ONNX Runtime, Tesseract and libheif have no practical WASI builds,
  and a WASM runtime adds 10–20 MB to the core, which defeats its purpose.
- **Keep the monolith and rely on feature slimming** — rejected: measured `__text` already sits on
  the arm64 branch cliff, and the planned engines add another 30–40 MB that slimming cannot absorb.
