---
type: Concept
title: Harden Harness
x-ai-rulez:
  kind: context
  id: harden-harness
  metadata:
    priority: high
---

# Harden Harness

`tests/harden.rs` is the real-OSS canary harness. `#[ignore]`-gated; run with:

```bash
cargo test --release --test harden -- --ignored --nocapture
```

## What it does

1. Clones (or refreshes) 8 real OSS repos under `/tmp/basemind-harden/`: `ripgrep`, `tokio`, `typescript`,
   `react`, `django`, `requests`, `gin`, and `ripgrep-shallow` (shallow clone smoke).

2. For each repo: `basemind scan`, then an **in-process git-ops measurement** (`measure_git_ops`):
   build the git-history index synchronously and time warm, microsecond-resolution indexed-vs-live
   latency for `commits_touching` (hot + rare path), `recent_changes`, and `window_commits`, plus the
   build time and on-disk index size. Then it sweeps the verb tools (`drive_tools`, names checked
   against `KNOWN_TOOLS`), capturing per-call latency + result shapes.

3. Asserts canaries (lower bounds, scan-resistant to upstream churn):
   - **tokio**: `code_refs("spawn")` `>= 50`, `find_files("src")` `>= 100`,
     `code_grep("fn spawn")` `>= 20`, `code_refs("Future", implementations)` `>= 20`,
     `code_search("spawn a task")` `>= 1`.
   - **django**: `code_refs("get")` `>= 50`, `git_log(query="fixed")` `>= 20` commits,
     `git_log(path="django/db/models/query.py")` `>= 10` commits, `git_log(author)` `>= 1` hit.
   - **react**: `code_symbols("useState")` `> 0`.
   - **ripgrep-shallow**: `any_truncated == true` (shallow-clone signal surfaces).
   - **every git repo**: the git-history index built (`commits > 0`), and on a repo with real history
     (`>= 1000` commits) indexed `commits_touching` is not slower than the live walk it replaces.

### Knobs

- `BASEMIND_HARDEN_NO_BUILD=1` — skip the release rebuild; reuse `target/release/basemind`. Use this for fast iteration.
- `BASEMIND_HARDEN_FEATURES=<set>` — cargo features to build/run with (default `full`). Set to `""`
  for default features only — needed where the `documents`/`memory`/`intelligence` stack can't
  compile; the harness records those tools as skipped and still measures scan + git-ops.
- `BASEMIND_HARDEN_REPO=<name>` — restrict to a single repo when debugging.
- Per-repo metrics land at `/tmp/basemind-harden-*.log`, the NDJSON results file, and `<results-dir>/gitops.md`.

#### Performance baselines

Measured on an Apple M4, default-feature build (`BASEMIND_HARDEN_FEATURES=""`): scan
of typescript (81 k files) ~18 s, django / react (7 k) ~2 s, tokio (861) ~0.4 s; git-history build
0.5-3.2 s. Indexed `commits_touching` is ~40 µs flat against ~2 ms for the live walk; the index is
6-22 % of `.git`. Investigate regressions beyond ~20% before merge.

The machine-readable baselines are `benchmarks/harden-baselines.json`, keyed by machine label
(`apple-m4`, `github-ubuntu-latest`) and feature set. `scripts/harden.sh` runs
`scripts/harden_baseline.py` at the end: for a machine and features with a baseline it flags a scan
or git-history build time more than 20% (and 500 ms) over it; otherwise it prints a candidate entry
and passes. `BASEMIND_HARDEN_BASELINE_STRICT=1` makes a flag fail the run.

#### Canary authoring

See the `harness-canary-authoring` skill. Canaries must be lower bounds (`>=`), call-site-dense,
and stable across repo releases. The `scan_cap = limit * 8` convention bounds work on common names.
Git-ops canaries avoid absolute-time thresholds (machine-dependent) — they assert the index built
and that indexed is not slower than live, gated on a minimum history depth.
