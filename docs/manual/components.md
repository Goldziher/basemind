# Components

Heavy engines — the precise import resolvers, embeddings, document extraction — ship as separate
verified helpers instead of inside the core binary (ADR-0063). The core keeps the extraction, the
stack-graph and `locals` resolvers, oxc, retrieval and the daemon; a helper answers one engine's
questions over a versioned protocol.

A helper is an out-of-process child. The core spawns it only when a scan needs it, verifies the
archive against `components.lock.json` before it runs, and kills it on its deadline or memory
ceiling. A crash fails that one batch; the scan carries on with the built-in engine.

## `basemind component`

| Command | Job |
|---|---|
| `component list` | Every component the lock names for this machine, its state (`installed`, `available`, `missing`, `corrupt`, `incompatible`), root, size and contracts. Grammars and models appear as data rows pointing at `basemind lang` and `basemind models`. |
| `component install <name>…` | Download and verify one or more components. `--offline` accepts only a cached or store copy; `--from <lock>` reads a lock from a file (a bundle or mirror); `--all-for-repo` installs what this repository enables. |
| `component update [<name>…]` | Re-download the locked artifact, replacing the cached copy. With no names, every installed component. |
| `component remove <name>…` | Delete a copy from the writable cache. A read-only store is never touched. |
| `component doctor [<name>…]` | Verify, spawn and handshake each component, including the identity check. Never downloads; exits 1 when one fails. |
| `component prune` | Delete cached objects the lock no longer references. `--older-than-days N` also drops objects unused for N days. |

Every command takes `--json`. `list` and `doctor` emit a `schema_version` envelope.

## `[components]`

```toml
[components]
install = "auto"          # or "never": a missing component falls back (or fails, below)
on_missing = "fallback"   # or "fail": the scan exits non-zero naming the component
enable = []               # components to install ahead of need (`component install --all-for-repo`)
disable = []              # components never run for this repository
idle_exit_secs = 300      # a helper unused this long is stopped
```

`[components.limits]` sets memory_mb (the resident-set ceiling of one helper) and deadline_secs (the
deadline of one call). Leaving either unset keeps the supervisor's default.

A component is attempted when a scan actually needs it, so a repository with no Python never
downloads the Python resolver. `disable` wins over `enable`; naming one component in both is a
config error. The operator's environment keeps the last word on where a component may come from:
`BASEMIND_OFFLINE`, `BASEMIND_COMPONENT_STORE`, `BASEMIND_COMPONENT_CACHE` and
`BASEMIND_RELEASE_BASE_URL` (see `docs/network.md`).

## When a component is missing

The built-in engine answers, so the scan and every query succeed. `index_status` reports the state
under `components`, with a `hint` naming the install command, and the scan summary says which
precise engine fell back. `on_missing = "fail"` turns that into a nonzero exit instead, for CI that
must not silently lose precision.

A scan the daemon serves never waits on a download. Under `install = "auto"` with
`on_missing = "fallback"` the daemon answers that scan from the built-in engine, records the
fallback, installs the component in the background (on its own slot, so it never holds the slot a
scan queues for) and then re-resolves only the indexed files of the languages that component serves
(`resolver-python`: the Python files), so the next query sees the precise engine without a full
rescan. `on_missing = "fail"` is not deferred this way: the workspace keeps installing inline and
fails, as a CLI scan does. The plain CLI keeps installing inline.

## Doctor

`component doctor` is the diagnostic to run first when a helper misbehaves. It checks the archive
size and digest, the manifest and its signature, then spawns the child and sends the `Describe`
handshake; the child's identity and protocol must match the verified manifest. It reports the
cache or store root it used and never reaches the network.
