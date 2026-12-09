# Findings

Read-through of the crates the targets cover, for panics, indexing, overflow and allocation driven
by decoded data. Line numbers are at the time of writing. Nothing here was confirmed by running a
target.

## Fixed

- `crates/tree-sitter-graph/src/parser.rs` `parse_integer_constant` and `parse_regex_capture`
  unwrapped `str::parse`, so a `.tsg` file with an integer constant above `u32::MAX` or a `$N`
  regex capture above `usize::MAX` panicked instead of returning a `ParseError`. Both now return an
  error (`InvalidIntegerConstant`, `InvalidRegexCapture`); tests are in
  `crates/tree-sitter-graph/tests/it/parser.rs`.

- `lsp-positions` (grapheme offsets, boundary and range panics, `trim_whitespace`) and the stack-graphs
  `arena.rs` length check are fixed.
- `basemind-component-protocol`: `pack_call` / `unpack_call` enforce `MAX_PAYLOAD`;
  `BatchFile::body_range` checks the `start`/`len` range; `ProbeRecord::hashed_digest` checks the
  16-byte digest.
- `basemind-engine-tower`: `Caller::call` returns `RetrievalError::Runtime` from inside an async
  runtime instead of panicking in `block_on`.

## Suspected, not fixed

### stack-graphs (`crates/stack-graphs/src`)

- `arena.rs:202-204`: `self.items.len() as u32` truncates, and `NonZeroU32::new_unchecked` is
  undefined behaviour if the arena ever holds 2^32 items. Unreachable at realistic sizes; a
  long-lived shared arena has no cap.
- `partial.rs` `with_offset` and `fresher_than` use `checked_add` and panic with a message on
  overflow; reaching it needs about 2^32 variables.
- `partial.rs:2195`, `2208`: `panic!` when halfopening a pre- or postcondition fails while
  concatenating two partial paths. The stitcher only joins compatible endpoints, so these need a
  graph the stitcher builds wrongly; `stack_graph_stitch` is the check.
- `cycles.rs:362`: `.expect("")` on `pop_front` assumes the cycle length never exceeds the
  appendages left.

### tree-sitter-stack-graphs (`crates/tree-sitter-stack-graphs/src/lib.rs`)

- `970` `panic!("index already remapped")` and the `unwrap`s on `node_for_id` / `add_*_node` at
  `996`, `1004`, `1038`, `1078`, `1094`, `1111`, `1135`, `1148`, `1156` assume the node ids the
  builder allocates never collide with nodes already in the target `StackGraph` for the same file.
  Building two sources into one file handle, or rules that inject nodes, are the cases to try.
- `724`: `transmute` extends the borrow of the parse tree to `'a`; the tree is returned to the caller
  after the graph that borrows it is built, which is sound only while the graph never outlives this
  function.

### tree-sitter-graph (`crates/tree-sitter-graph/src`)

- `parser.rs:287`: `Query::new(..).unwrap()` on the concatenation of every stanza query. Each
  stanza is validated alone, so the concatenation is valid only if no stanza ends in text that
  changes the meaning of the next (for example a trailing `;` comment is already caught alone).
  `tsg_parse` exercises it.
- `parser.rs:382`, `checker.rs:151`, `166`, `600`: `expect` on capture indexes the query is
  assumed to have.

### component-protocol (`crates/basemind-component-protocol/src`)

- Decoding goes through `rmp-serde` 1.3.1: strings are read with `take(len).read_to_end`, so a
  declared length does not allocate ahead of the data, and nesting is capped at 1024 levels. An
  unknown field is skipped recursively up to that depth.

### basemind-agents (`crates/basemind-agents/src`)

- No panic on external input found in `frames.rs` (frame length and value count are bounded before
  buffering) or `event.rs` (all truncation walks to a char boundary). The harness parsers are
  private to the crate, so no target reaches them; a target needs a `#[doc(hidden)]` export first.
