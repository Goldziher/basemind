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

## Suspected, not fixed

### lsp-positions (`crates/lsp-positions/src/lib.rs`)

- `all_chars` (184-208) gives a character that is not the first of a multi-character grapheme
  cluster the index of the next cluster, and `unwrap_or(true)` on the exhausted peek keeps
  incrementing, so the end sentinel of a line whose last cluster has several code points is one too
  high. `"e\u{301}x"` yields `[0, 1, 1, 2]` where `[0, 0, 1, 2]` is the cluster index, and
  `"e\u{301}"` ends at 2 where `Offset::string_length` says 1. `for_grapheme_offset` (398-413) then
  returns the combining mark, a position inside a cluster, for the grapheme after it. An ignored
  test in `crates/lsp-positions/tests/proptests.rs` states the expected values. Not changed: the
  fix alters the grapheme column of every position after a multi-code-point cluster, and nothing
  could be run to check the consumers.
- `for_utf8_offset` (388-394) and `for_grapheme_offset` (398-403) `unwrap` a binary search, so
  `for_line_and_column` (326) and `for_line_and_grapheme` (354) panic when the column is not a char
  boundary of the line or lies past its end. The doc comments state the arguments but not the
  panic.
- `PositionedSubstring::from_range` (228-229) and `from_line` (241-242) slice the string and panic
  on a non-boundary or out-of-range offset.
- `position_for_node` (346-347) computes `byte_offset - position.column`, which underflows (a panic
  in debug, a wrapped offset in release) when a tree-sitter node's column exceeds its byte offset.
- `trim_whitespace` (274-301) subtracts the grapheme count of the trimmed ends from the whole;
  a cluster that spans the trimmed edge (a space followed by a combining mark) leaves a wrong
  `grapheme_length`. The subtraction does not appear to underflow.

### stack-graphs (`crates/stack-graphs/src`)

- `arena.rs:202-204`: `self.items.len() as u32` truncates, and `NonZeroU32::new_unchecked` is
  undefined behaviour if the arena ever holds 2^32 items. Unreachable at realistic sizes; a
  long-lived shared arena has no cap.
- `partial.rs:150`, `218`: `with_offset` adds two `u32` values without a check and builds a
  `NonZeroU32` with `new_unchecked`; an overflow wraps to 0 (release) or panics (debug).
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

- `sidecar.rs:28`: `MAX_PAYLOAD` is documented as the frame cap but neither `pack_call`,
  `unpack_call` nor the `decode_*` functions enforce it; only alef's transport does.
- `wire.rs:117-131`: `BatchFile::start` and `len` are `u32` offsets into the call body with no
  check in this crate. A consumer must use `checked_add` and compare with the body length.
- `wire.rs:292-306`: `ProbeRecord::digest` is documented as 16 bytes for `hashed` and absent
  otherwise, but any `Vec<u8>` decodes.
- Decoding goes through `rmp-serde` 1.3.1: strings are read with `take(len).read_to_end`, so a
  declared length does not allocate ahead of the data, and nesting is capped at 1024 levels. An
  unknown field is skipped recursively up to that depth.

### engine-tower (`crates/basemind-engine-tower/src`)

- `classify.rs:15-37` is total over any error string. `caller.rs:41` calls `Handle::block_on`,
  which panics when the caller is a task on that runtime; the type docs say so, nothing enforces it.

### basemind-agents (`crates/basemind-agents/src`)

- No panic on external input found in `frames.rs` (frame length and value count are bounded before
  buffering) or `event.rs` (all truncation walks to a char boundary). The harness parsers are
  private to the crate, so no target reaches them; a target needs a `#[doc(hidden)]` export first.
