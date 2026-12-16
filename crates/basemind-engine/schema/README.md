# basemind config schemas

Each file in this directory is a **versioned JSON Schema (Draft 2020-12)**
snapshot for a major version of the basemind config format. The schemas are
**derived from the Rust types**, not the other way around.

## Source of truth

The Rust structs in `crates/basemind-engine/src/config/v1.rs` (and the sub-configs under
`crates/basemind-engine/src/config/documents.rs`) carry `schemars::JsonSchema` derives. The snapshot
in `basemind-config-v1.schema.json` is regenerated from
`schemars::schema_for!(ConfigV1)` and asserted byte-equal by
`tests/config_schema.rs`. Drift in either direction fails CI.

Hand-editing the schema file is forbidden. To update the snapshot after a
config change, run:

```sh
cargo test --features intelligence --test config_schema -- --ignored regenerate_schema
```

## Versioning policy

- New schema = new file. `basemind-config-v1.schema.json` is immutable once
  shipped; v2 lands as `basemind-config-v2.schema.json`.
- The TOML config carries a top-level `$schema` field. Validation picks the
  matching schema by that value.
- No migration chain exists yet: v1 is the only schema. When v2 lands, add a
  `v1 -> v2` migration step to the config loader and expose a
  `basemind config migrate` subcommand that rewrites the user's TOML in place.
