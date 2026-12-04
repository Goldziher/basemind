"""Gold for `context`: a Rust fn or method -> the working set `basemind code context --symbol` must hold.

`basemind code context` (#681, CLI-only) packs the definitions around a task under a token budget.
A task seeds it with a fn or method whose name is defined exactly once in the repository (so the
gold is unambiguous) through `symbol`, and asks for one pack at each of the `--budgets`, so the eval
reports the recall of the gold definition and the tokens the pack spent per budget. The gold is the
definition, `path:line` (the first line after attributes and doc comments); the answer reports where
the definition starts, so each task carries `line_slack` for the attributes and doc comments between.

Baseline (the manual sequence of ADR-0047, run through the shell, ADR-0031 rule 5): the search for
the name (`git grep -n -w`), the file's definition lines, and the body read with `sed -n`. It is
scored with the `grep_lines` reader against the same gold, so recall at equal budget is comparable;
the kind is reducing (the pack must cost fewer tokens than the sequence at equal recall).
"""

from __future__ import annotations

import argparse
import sys
from collections import defaultdict

import _common as c
import _rust as r
from gen_rust import KEYWORDS, RS, loc, unique_fns

DEFAULT_BUDGETS = "500,1500,6000"


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    c.add_common_args(p, ext_default="rs")
    p.add_argument("--budgets", default=DEFAULT_BUDGETS, help="comma-separated token budgets, one task each")
    a = p.parse_args()
    if a.ext != "rs":
        p.error("--ext must be rs: the gold comes from rust_gold")
    budgets = [int(b) for b in a.budgets.split(",") if b]

    repo = c.Repo(a.repo, a.exclude, a.ext, a.max_bytes)
    recs = r.records(list(repo.blobs(repo.files())))
    print(r.summary(recs), file=sys.stderr)
    defs = [d for d in r.by_type(recs, "def") if d["kind"] in r.NAMED_KINDS]
    def_count: dict[str, int] = defaultdict(int)
    for d in defs:
        def_count[d["name"]] += 1
    pool = sorted(
        (d for d in unique_fns(defs) if def_count[d["name"]] == 1 and len(d["name"]) >= 5),
        key=lambda d: (d["path"], d["line"]),
    )
    rng = repo.rng("context", a.seed)
    outline = f"(^|[^A-Za-z0-9_])({KEYWORDS})[[:space:]]+[A-Za-z_]"
    tasks = []
    for d in c.sample(rng, pool, a.n):
        grep = [
            f"git grep -n -w -F -e {c.shell_quote(d['name'])} -- {RS}",
            f"git grep -n -E {c.shell_quote(outline)} -- {c.shell_quote(d['path'])}",
            f"sed -n '{d['start']},{d['end']}p' {c.shell_quote(d['path'])}",
        ]
        for budget in budgets:
            tasks.append(
                {
                    "id": f"context-{len(tasks):04d}",
                    "mode": "context",
                    "args": {"symbol": d["name"], "token_budget": budget},
                    "gold": [loc(d)],
                    "scoring": "set",
                    "line_slack": max(0, d["line"] - d["start"]) + 1,
                    "meta": {"path": d["path"], "token_budget": budget},
                    "baseline": {"grep": grep, "items": "grep_lines"},
                }
            )
    c.emit(tasks, a.out)


if __name__ == "__main__":
    main()
