# basemind-fuzz-comms

cargo-fuzz targets for the daemon wire protocol, agent comms v2 and the `basemind agent` front
ends. The crate is outside the workspace (empty `[workspace]`), depends on `basemind` by path with
the `comms` and `test-support` features, and needs a nightly toolchain and `cargo install cargo-fuzz`.

Run from the repository root. Every target takes the same limits and writes its corpus under
`/tmp/basemind-fuzz/comms/<target>`:

```sh
mkdir -p /tmp/basemind-fuzz/comms/<target>
cargo +nightly fuzz run --fuzz-dir fuzz/comms <target> /tmp/basemind-fuzz/comms/<target> \
  -- -rss_limit_mb=2048 -timeout=5 -max_total_time=600
```

A crash is written to `fuzz/comms/artifacts/<target>/`; reproduce it with
`cargo +nightly fuzz run --fuzz-dir fuzz/comms <target> fuzz/comms/artifacts/<target>/<file>` and
minimise it with `cargo +nightly fuzz tmin --fuzz-dir fuzz/comms <target> <file>`.

## Targets

| Target | Input | What it checks |
| --- | --- | --- |
| `wire_frames` | a byte stream of `u32` big-endian length + msgpack frames | `holds_whole_frame` (truncated, oversized and zero-length frames, interleaved frames), then every body decoded as `CommsRequest` and `CommsOut`; a decoded request re-encodes and decodes |
| `wire_json` | JSON text | the JSON shape of `CommsRequest`, `CommsResponse` and `CommsOut`; decoded values round-trip through JSON and msgpack |
| `comms_ids` | text | thread ids (`t-xxxxxx`), message ids (`t-xxxxxx.N`), actors, principals, sub-names, replay keys, repository keys, the store's agent id: print-back, re-parse, serde round trip, bounded echo, `ThreadId` bit codec |
| `comms_cursor` | structured | cursor decode for the inbox and thread listings: an accepted cursor has exactly one spelling, and one issued for another actor, mode, listing or `archived` flag is refused |
| `comms_fields` | structured | flat `agent_post`, `agent_inbox` (plain and `--announce`) and `agent_threads` fields into typed requests; accepted requests obey the body, recipient, path, wait and cursor rules |
| `comms_text` | structured | subject, query, thread path(s), body and inline cut, `as` composition, hook sub-names, derived identity parts, identity resolution |
| `comms_tools_json` | tool selector byte + JSON | the `AgentPostParams`, `AgentInboxParams` and `AgentThreadsParams` bodies run against a real Fjall store that persists across inputs (reopened every 400) |
| `comms_ops_sequence` | structured op list | post, reply, every inbox read, listing, discovery, join, leave, invite and archive by three agents with sub-identities against a fresh store; page size, response budget, inline cut and repeatability of reads that move nothing |
| `agent_cli_args` | structured argv | the `basemind agent post|inbox|threads|status|cleanup|hook` grammar and the requests the flags build |
| `hook_event` | bytes | the host event JSON on stdin of `basemind agent hook`; the injected `as` is a valid sub-name and the rest of the input is kept |
| `workspace_ids` | structured | caller-supplied workspace and group ids (they name directories) and the rescan target built from them |
| `http_auth_inputs` | bytes | the `Authorization` header value, the bearer comparison and the `http.addr` portfile parse |

`comms_ops_sequence` opens a store per input and runs a few hundred executions a second; the other
targets run in the tens of thousands.

## Not covered here

- The socket server itself (accept gate, first-byte deadline, per-link read-ahead, slow and
  never-reading peers) is a process behaviour: `scripts/hardening/daemon_wire_fuzz.py` drives it
  black-box against a real daemon.
- `Broker::handle` dispatch needs a live registry and workspace pool; the black-box script covers
  its session rules (`Hello` once, requests before `Hello`).
- `parse_target` of the HTTP front end (`?root=&workspace_id=&group_id=`) is private; the ids it
  hands on are covered by `workspace_ids`.
