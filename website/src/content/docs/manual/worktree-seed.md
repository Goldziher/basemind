---
title: Worktree seeding
description: "Reusing an indexed worktree's file map for a new one: the tree key, the donor lookup and what to measure first."
---

This page is the same text as `basemind manual worktree-seed`, which a binary prints offline.

The first scan of a new linked worktree walks, stats and hashes every file, even when its git tree
equals one of another worktree of the same repository that is already indexed. This page records
what exists, what is measured, and what the seed does and what must still be measured. It is for
people working on or operating basemind.

## What exists

`[scan] seed_worktree_map` (off by default) makes the first scan of a view that holds no entry yet
look for a donor and, when one exists, index the files its checkout vouches for from the stored
blobs instead of reading them (a file whose donor content has no current grep-bloom row is still
read once to backfill that row). Everything else about the scan is unchanged.

- **The key** is the git tree id of `HEAD`, from the provenance a scan records in the file map
  (`index_status` shows it as `provenance.revision.tree`). A commit id is the wrong key: two commits
  can share a tree. A work tree with a staged, modified or untracked file has no key, because its
  tree does not describe the files on disk, and is never seeded.
- **A donor** is the working-view file map of another workspace of the same repository group whose
  recorded tree equals the key, whose build has the same blob format, extract epoch, code digest and
  document digest, and which is complete (no rebuild pending, at least one file). At most 16 sibling
  maps are decoded per lookup.
- **The outcome** is one `worktree seed plan` line at `info` level (`RUST_LOG=basemind=info`):
  `NoKey(Dirty | NoTree | NoRevision)`, `NoDonor { considered }` or `Donor { workspace, files }`,
  with `lookup_ms`. Every miss means the scan runs as it does without the setting.
- **The proof, per file.** The donor's file map is evidence, never state: it is not copied into the
  view. A donor entry records the git blob id the donor's checkout vouched for when it read the
  file, paired with the content hash it computed. This worktree's staging index vouches that its
  file is the blob with the same id (a regular file, the stat git recorded, an entry that is not
  racily clean), so the file has that content hash with no read. No mtime of the donor is compared
  with anything. The entry must also have the file's language, a current extract epoch, content
  rows and a line count; the file must be a regular file (not a link) of the recorded size within
  the size cap; and the extraction blobs of the hash must be present (intact when the pass verifies
  blobs), with the outline of the current epoch and language. When code search is on, the chunk
  sidecar must be current for the chunk settings and, when the pass embeds, reusable for the
  embedder, so that the keyword postings and the vector row descriptor come from it without the
  bytes. A miss at any step sends that one file down the ordinary read path.
- **The writes are the reused-extraction branch's.** For a seeded file the scan stages the same
  symbol and call rows, keyword postings and grep bloom a read of the file would, reports it as
  `Updated` with `reused`, and records an entry with this worktree's own size and stamp, so the
  next scan finds the file unchanged. The resolve pass and every cross-file row are produced by the
  scan as before. The candidate walk is still done.

What the proof trusts: that the donor's map pairs each recorded blob id with the hash of the content
it was read from (the same pairing the checkout-index gate of a single view already trusts), that a
blob stored under a hash holds that content, and that both worktrees write the same bytes for one
blob (the blob id is of the committed content, so a worktree whose line-ending or filter
configuration differs from the donor's, for example a per-worktree `core.autocrlf`, would pair a
shared id with different bytes; leave the setting off in such a repository). A donor file map torn by a crash fails to decode
and is passed over; a donor entry whose blobs are gone is not taken.

## What is not built

- **Cloning the donor's per-view rows or copying its map.** The rows that describe a path live
  under the view's own id in the group index (ADR-0028), and writing them from the stored blobs is
  what the seed does; a copied map without them would call files unchanged that the view holds no
  rows for.
- **Keying maps by tree id for A, B, A.** A branch switch back to an earlier tree finds no retained
  map, because a view keeps only its latest. Seeding applies to a view with no entries, not to a
  switch.
- **Skipping the walk.** The candidate walk and the git index read still cost a stat per file.

## What to measure first

Build the clone only if the numbers say the walk and hash are still the cost. Run the benchmark on a
large, clean checkout that does not track a `basemind.toml`:

```sh
benchmarks/index/worktree_seed.py --bin target/profiling/basemind --repo <checkout> \
  --out /tmp/worktree-seed --other-rev HEAD~1
```

For each of `seed_off` and `seed_on` it records wall, user, sys, peak RSS and the file count of:

| Step | What it is |
|---|---|
| `primary` | cold scan of the checkout: the donor |
| `second_cold` | cold scan of a new linked worktree at the same commit: what a seed would shorten |
| `second_warm` | the same worktree scanned again unchanged: the floor a seed could reach |
| `switch_other`, `switch_back` | the worktree moved to another revision and back: the A, B, A case |

`second_cold - second_warm` is the upper bound of what a file-map seed saves, and the script prints
it. Numbers to gather, on the 100 000 file corpus of `benchmarks/harden-baselines.json`:

- the three timings above, with `user` and `sys` split (a `sys` time far above `user` means the cost
  is syscalls of the walk and the reads, not extraction);
- the `lookup_ms` of the plan line and whether it reported `Donor` for `second_cold`;
- the count of files indexed by both variants, which must be equal.

Decision rule: build the row clone only if the upper bound is at least 30 % of `second_cold` and the
plan reports `Donor` on the second worktree. If it is lower, the cost is the per-file rows and the
resolve pass, which a seed does not remove, and the work belongs there.

## Remaining work, in order

1. Gather the numbers above and record them in `benchmarks/harden-baselines.json`. None has been
   taken for the mechanism above; the setting stays off until they decide it.
2. Compare a seeded view with a scan from scratch beyond the file map: the resolution rows, the
   BM25 statistics and the answers of `refs`, `callers`, `impact` and `code_search`.
3. Retain a map per tree id so a branch switch A, B, A reuses the first map.
