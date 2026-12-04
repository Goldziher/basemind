---
type: Decision
title: Schema And Blob Compat
x-ai-rulez:
  kind: rule
  id: schema-and-blob-compat
  metadata:
    priority: high
---

# Schema + Blob Compatibility

basemind persists state in two serialized forms: msgpack blobs under `<data dir>/cache/blobs/v<schema>/<hash>.{fm,chunk,rref,doc}.msgpack` (content-addressed, one namespace per blob schema) and the Fjall keyspace under `<data dir>/cache/groups/<group>/index.fjall/`, one per repository group, shared by every worktree and view of it (ADR-0028, ADR-0036). Both have explicit schema versions. An older index is wiped and rebuilt, a newer one is refused; blobs of another schema live in another namespace and are never read. The policy is ADR-0025.

- One constant per persisted format in `crates/basemind-engine/src/version.rs`: `BLOB_FORMAT` (the blob `SCHEMA_VER` and the namespace `cache/blobs/v<format>/`), `INDEX_FORMAT` (`INDEX_SCHEMA_VER`), `GIT_CACHE_FORMAT` and `GIT_HISTORY_FORMAT`. The release minor is an input to none of them.
- A format constant is bumped in the change that alters what is serialized, never by a release. A release that bumps none opens the previous release's stores as they are; a bump rebuilds only the store whose constant moved. Changed extractor output for unchanged files (a grammar or `.scm` query change) bumps `EXTRACT_EPOCH` or a format constant.
- Patch releases MUST be blob-and-index-compatible: no format constant moves in a patch.
- Wipe-on-mismatch is the explicit migration story: the next `basemind scan` rebuilds from source. Never silently accept a mismatched version.
- Backward-compat shims (`#[serde(default)]`, optional fields) are fine inside a minor version — e.g. adding `start_row` to `Call` did not require a bump because older blobs still deserialize.
- New variants on stable enums (e.g. `SymbolKind`) extend the tail; do not reorder existing variants because `symbol_kind_byte()` in `crates/basemind-engine/src/index/keys.rs` maps them to fixed `u8` ordinals.
- Schema bumps are pre-approved as part of a minor release cut. Mention the bump in the release notes (CHANGELOG `## [0.X.0]`).
