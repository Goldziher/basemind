# Comms read-through: wire data in `src/comms`, `src/cli/agent`, `src/mcp/agent_tools`

Static read, not run. Scope: everything that decodes bytes or text from a peer (the daemon socket,
the relay handshake, the HTTP front end, the tool and CLI fields, the hook's stdin) and the store
code those reach. Findings are ordered by how much they matter; "fixed" ones carry a test.

## Fixed

- `src/cli/agent/hook.rs:118` `run_for` read the event with `read_to_string`, so a stdin that was
  not UTF-8 made `basemind agent hook` exit non-zero. Its own doc says it never fails on an event it
  cannot read. It now reads bytes and parses with `serde_json::from_slice`
  (`an_event_that_is_not_text_is_ignored_not_an_error`).
- `src/comms/agents_hub.rs` `AgentHub::read`: the daemon accepted `wait_secs > 0` beside a read by
  id, a history read (`unread: false`) and an announcing read. The tools and the CLI refuse those
  (`InboxCall::from_fields`, `inbox_call`), but a wire client skips them, and a history read of an
  empty thread then held its link open, re-reading on every post anywhere in the store, for up to
  40 s. It now answers `field_not_applicable` at once
  (`a_wait_beside_a_read_that_has_nothing_to_wait_for_is_refused_not_held_open`).

## Resolved without a code change

- `agent inbox --limit 0` against `agent threads --limit 0`: both mean a page of 1
  (`docs/comms-v2.md` "limit of 0 means 1"; `effective_limit`, `deliverable`, `listing_page`; the
  conformance case `limit_is_clamped_to_one_and_to_the_maximum`). The "(no messages)" that was seen
  is the marking read having already delivered the message: a second `agent inbox` prints it
  whatever `--limit` is. The manual page and the `--limit` help now say so, and tests pin both
  commands.

## Suspected, not fixed

1. A link that stalls mid-frame is never dropped. `UdsLink::recv` (`src/comms/frontend_uds.rs:77`)
   and the named-pipe twin (`src/comms/frontend_named_pipe.rs:125`) read until a frame is whole with
   no deadline; only the first byte has one (`accept_gate::FIRST_BYTE_TIMEOUT`, 30 s). 256 peers that
   send one byte of a prefix hold every connection slot and the idle reaper's link count for as long
   as they stay connected, and every other client waits in the listen backlog. Same-user only (peer
   credentials are checked), so it is a robustness issue, not a privilege one. A per-frame read
   deadline once a frame has started (not between frames: an idle link is by design) would close it.
   `daemon_wire_fuzz.py` (`slow_loris`, `silent_flood`) measures both.
2. `src/comms/daemon_agents.rs:30,65-82` `Hello` registers any existing directory a client names as
   a workspace in the machine registry (`registrable` only canonicalizes it and requires a parent),
   and derives a repository key from it, without the root guard `scan` and `serve` apply. A same-user
   client can fill `workspace workspaces` with arbitrary paths. Cheap to bound: register only a root
   the guard admits.
3. `src/cli/agent/hook.rs:118` still reads all of stdin (`read_to_end`), and
   `src/comms/http_auth.rs:212` `read_portfile` reads the whole portfile (`read_to_string`) with no
   size cap. Both inputs are local and trusted by construction; a `take()` of a few MiB would make
   the bound explicit.
4. `src/comms/v2/api.rs:656` `normalize_subject` calls a subject "one line" and refuses
   `char::is_control`, which does not cover U+2028/U+2029 (line and paragraph separators), the bidi
   overrides (U+202A..U+202E, U+2066..U+2069) or zero-width characters. The CLI prints subjects in a
   tab-separated line (`src/cli/agent/render.rs`), so a subject can still fake a column or reorder
   the text a terminal shows. Decide whether the rule is "no Cc" or "no Cc/Zl/Zp/bidi".
5. `src/comms/transport.rs:50-57` a link reads ahead up to 64 requests or 16 MiB of encoded requests
   while one runs, and its read buffer can hold one more frame, so a link can cost tens of MiB and
   256 links a few GiB. Within the documented caps and only while requests are slow to serve
   (arithmetic, not measured); `wire_frames` and the `never_reads` scenario are where to look.
6. `src/comms/v2/store/inbox.rs:257` `.expect("the best lane has a front")` and
   `src/comms/agents_hub.rs:563` `unreachable!("a key is either joined or registered")` are
   invariants of the surrounding loop, correct today (the `best` lane was chosen from the lanes with
   a front; the map entry was matched vacant or occupied under one lock). A refactor that moves
   either across an await or a lock would make them reachable by a wire client. Not a bug now.

## Read and found sound

- Frame length handling: `holds_whole_frame` runs before the codec reserves anything
  (`src/comms/transport.rs:36`), the cap is checked on the declared length, `buf.len() - 4` cannot
  underflow because the prefix is present, and `relay::read_frame` grows with what arrives.
- Ids: `ThreadId::bits` (`ids.rs:233`) and `Actor::principal`/`sub` (`ids.rs:376,385`) slice only
  validated ASCII ids; `MessageId::parse` refuses a sign, a leading zero and overflow;
  `bounded_echo` backs off to a char boundary.
- Cursors: `Cursor::bound_rest` checks `is_ascii` before `split_at`, so a multi-byte character
  cannot split; an accepted cursor has one spelling.
- `http_auth::presented_token` indexes `raw[7..]` only after byte 6 matched an ASCII space.
- `identity::derived_principal`'s `expect` holds: at most 16 + 24 + 6 bytes of `[a-z0-9-]`.
- Store key parsers (`store/keys.rs`) check the length before slicing.
