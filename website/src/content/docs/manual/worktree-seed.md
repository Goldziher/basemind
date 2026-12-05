---
title: Worktree seeding
description: "Reusing an indexed worktree's file map for a new one: the tree key, the donor lookup and what to measure first."
---

This page is the same text as `basemind manual worktree-seed`, which a binary prints offline.

The first scan of a new linked worktree walks, stats and hashes every file, even when its git tree
equals one of another worktree of the same repository that is already indexed. This page records
what exists, what is measured, and what must hold before a seed changes what a scan does. It is for
people working on or operating basemind.

## What exists

`[scan] seed_worktree_map` (off by default) makes the first scan of a view that holds no entry yet
look for a donor and log the outcome. It changes nothing the scan indexes.

- **The key** is the git tree id of `HEAD`, from the provenance a scan records in the file map
  (`index_status` shows it as `provenance.revision.tree`). A commit id is the wrong key: two commits
  can share a tree. A work tree with a staged, modified or untracked file has no key, because its
  tree does not describe the files on disk.
- **A donor** is the working-view file map of another workspace of the same repository group whose
  recorded tree equals the key, whose build has the same blob format, extract epoch, code digest and
  document digest, and which is complete (no rebuild pending, at least one file). At most 16 sibling
  maps are decoded per lookup.
- **The outcome** is one `worktree seed plan` line at `info` level (`RUST_LOG=basemind=info`):
  `NoKey(Dirty | NoTree | NoRevision)`, `NoDonor { considered }` or `Donor { workspace, files }`,
  with `lookup_ms`. Every miss means the scan runs as it does without the setting.

## Why a file-map copy is not enough

In a group index (ADR-0028) the rows that describe a path (BM25 forward rows, import targets,
resolved references, the view's BM25 statistics) are stored under the view's own id. A map copied
from the donor would call every file unchanged while the new view holds none of those rows, so
code search and cross-file answers would be empty for it, and the scan would not repair that. A seed
that is correct has to clone the donor's per-view rows with the map, under the new view id, or let
the drive write them from content it does not re-read. Cross-file rows depend on the whole tree, so
they are cloned only when the key matches exactly, never for a near match.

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

1. Gather the numbers above and record them in `benchmarks/harden-baselines.json`.
2. Clone the per-view rows of the donor under the new view id (the path-keyed keyspaces and the
   view's BM25 statistics), in one group-locked step that fails closed to the unseeded scan.
3. Adopt the donor's `files` after the clone, so the checkout index's recorded blob ids vouch for
   each file (`FileEntry::git_oid`); entries it does not vouch for are read and hashed as today.
4. Key the maps by tree id so a branch switch A, B, A reuses the first map; the lookup of this page
   already finds a donor by tree.
5. Prove a seeded view equals a full scan: the same files, rows, BM25 statistics and answers.
