---
title: Exit codes
description: "What each CLI exit status means."
---

This page is the same text as `basemind manual exit-codes`, which a binary prints offline.

| Code | Meaning |
|---|---|
| `0` | Success. |
| `1` | Runtime error. `basemind doctor` also exits 1 when a check fails. |
| `2` | Usage error: an unknown flag or argument, an invalid `rescan` path, or a destructive command without `--yes`. |
| `3` | Busy: another process holds the workspace writer lock, or the daemon a scan was forwarded to is stopping. Retry later. |
| `4` | A required daemon is unreachable. |
| `5` | Capped: a full scan stopped at the workspace index byte cap. The files already indexed are kept. Raise `BASEMIND_WORKSPACE_MAX_INDEX_MB` (or the cap in `settings.toml`) and rerun. |
| `130` | Interrupted by Ctrl-C. Work already committed is kept and the index stays consistent. |

A failed command prints `Error:` and the cause chain on stderr. An MCP tool never exits: a failure
the caller can fix is a tool result with `isError` whose text names the fix.
