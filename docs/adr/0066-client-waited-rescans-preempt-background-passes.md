---
status: accepted
date: 2026-12-16
amends: ["0045"]
---

# ADR-0066: Client-waited rescans preempt background passes, and a stop cancels them

- **Deciders:** Na'aman Hirschfeld
- **Related:** amends ADR-0045 rule 1; ADR-0039 (forwarded CLI calls), ADR-0062 (the pool core), #1036, #928

## Context

A client-less whole-tree pass (the boot catch-up, a watcher's pass over dropped events, the embedding
follow-up) holds a workspace's store lock for as long as it runs: minutes on a monorepo of tens of
thousands of files. Every named-path rescan queued behind it, waited `BASEMIND_SCAN_WAIT_SECS` and
failed `rescan_busy`, so an edit did not become visible. The same passes counted as the daemon's own
work, so `basemind comms stop` was refused as `daemon_busy` for as long as one ran (ADR-0045 rule 1
lists "work of its own"). A rescan naming a path that was created and deleted before the index saw it
failed instead of doing nothing.

## Decision

1. **A scan is client-waited or background.** A background pass is one nobody waits for. Only a
   background pass is ever preempted.
2. **A client-waited rescan of named paths preempts the background pass holding its workspace's
   store lock**, by tripping that pass's own cancellation token (a child of the drain token, so the
   drain is not tripped). The pass stops at its next per-file check with what it committed. A
   background pass queued for the lock lets waiting clients go first.
3. **A preempted background pass resumes** once no client waits for the workspace, by running again:
   a whole-tree pass judges every file by its stat and hash, so the files it already committed are
   skipped. Counts of every attempt are added up; an attempt that only coalesced with another pass's
   result adds nothing. Resumes are not limited in number: each starts only once no client waits, and
   only the drain ends the pass early (reported cancelled; a preempted or capped pass never is). A
   background pass that times out on the store lock retries with a growing wait, and one that fails
   after an attempt committed work carries that work's counts to its caller.
4. **The catch-up's embedding follow-up runs in batches** of owed documents, one scoped scan each,
   so the lock is released between batches.
5. **ADR-0045 rule 1 is narrowed.** A daemon refuses `Stop` (`daemon_busy`) for relay sessions and
   handshakes, HTTP requests in flight, and work a client waits on: a forwarded rescan, a blob
   sweep, an operator's cleanup, a git-history sync a client requested and waits on the reply of.
   Work no client waits on (a hosted workspace's catch-up and embedding passes, its own
   git-history syncs) is passive: `Stop` is accepted, the drain cancels the passes, the answer
   waits up to ten seconds for them to end, and the shutdown signal follows it.
6. **A rescan whose named paths are all missing on disk and not in the index does nothing.** Paths of
   a mixed list that can be rescanned still are; an empty resolved list is never read as a whole-tree
   scan.

## Consequences

- A rescan after an edit completes in the time of its own scan, however long a background pass was
  running.
- A git-history sync cannot be cancelled; a stop waits for it only up to the grace and the drain then
  proceeds as it does for any blocking thread.
- A whole-tree client rescan does not preempt: it coalesces with the background pass's result.
  When it cannot take the lock within `BASEMIND_SCAN_WAIT_SECS` while a background pass holds it,
  its `rescan_busy` names that pass and how long it has held the lock.
