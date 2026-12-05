#!/usr/bin/env python3
"""Measure what the first scan of a second worktree costs, and how much of it a seed could save.

For each variant (`[scan] seed_worktree_map` off and on) the script uses an empty, isolated data
home and runs:

1. `primary`: a cold scan of the repository checkout, which indexes the tree the donor holds.
2. `second_cold`: a cold scan of a new linked worktree at the same commit, the scan a seed
   would shorten. Its `worktree seed plan` log line says whether a donor was found.
3. `second_warm`: a second scan of that worktree with nothing changed. Every file is vouched for by
   the stored map, so it is the floor a seed could reach: the walk and the stat of every file.
4. `switch_back` (with `--other-rev`): the worktree switches to another revision and is scanned,
   then returns to the first one and is scanned again; the last scan is the A, B, A case.

`second_cold - second_warm` is the most a file-map seed can save on the second worktree; the
decision rule is in `docs/manual/worktree-seed.md`. The two variants must agree on the indexed file
count, which the script checks: a seed may only change time.

The script runs the binary it is given and writes only under `--out`; it never touches a real
workspace's cache. It needs git and the standard library only.

    benchmarks/index/worktree_seed.py --bin target/profiling/basemind --repo <checkout> --out /tmp/seed
"""

from __future__ import annotations

import argparse
import json
import os
import re
import resource
import subprocess
import sys
import time
from dataclasses import asdict, dataclass
from pathlib import Path

SEED_SETTING = "seed_worktree_map"
PLAN_LINE = re.compile(r"worktree seed plan.*")
FILES_LINE = re.compile(r"(\d[\d,]*)\s+files?\b", re.IGNORECASE)


@dataclass
class Sample:
    """One timed scan."""

    variant: str
    step: str
    wall_s: float
    user_s: float
    sys_s: float
    max_rss_mb: float
    files: int | None
    seed_plan: str | None


def run(cmd: list[str], cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        sys.exit(f"command failed ({result.returncode}): {' '.join(cmd)}\n{result.stderr}")
    return result


def scan(binary: Path, root: Path, env: dict[str, str], variant: str, step: str) -> Sample:
    """Run `basemind scan --root <root>` and read its cost from the children's rusage."""
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.perf_counter()
    result = run([str(binary), "scan", "--root", str(root)], root, env)
    wall = time.perf_counter() - started
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    log = result.stdout + result.stderr
    plan = PLAN_LINE.search(log)
    files = FILES_LINE.search(result.stdout)
    # ru_maxrss is bytes on macOS and kilobytes on Linux; it is the largest child so far.
    rss_scale = 1 if sys.platform == "darwin" else 1024
    return Sample(
        variant=variant,
        step=step,
        wall_s=round(wall, 3),
        user_s=round(after.ru_utime - before.ru_utime, 3),
        sys_s=round(after.ru_stime - before.ru_stime, 3),
        max_rss_mb=round(after.ru_maxrss * rss_scale / 1_000_000, 1),
        files=int(files.group(1).replace(",", "")) if files else None,
        seed_plan=plan.group(0) if plan else None,
    )


def write_config(root: Path, seed: bool, env: dict[str, str]) -> None:
    """Point the worktree at the variant's setting through its own, git-excluded `basemind.toml`.

    The file is excluded rather than left untracked and visible: a work tree with an untracked file
    has no tree key, so the setting would be measured against a key miss.
    """
    exclude = Path(run(["git", "rev-parse", "--git-path", "info/exclude"], root, env).stdout.strip())
    exclude = exclude if exclude.is_absolute() else root / exclude
    exclude.parent.mkdir(parents=True, exist_ok=True)
    with exclude.open("a", encoding="utf-8") as handle:
        handle.write("/basemind.toml\n")
    (root / "basemind.toml").write_text(f"[scan]\n{SEED_SETTING} = {str(seed).lower()}\n", encoding="utf-8")


def require_clean_untracked_config(repo: Path, env: dict[str, str]) -> None:
    """The repository must be clean and must not track a `basemind.toml` the script would overwrite."""
    if run(["git", "status", "--porcelain"], repo, env).stdout.strip():
        sys.exit(f"{repo} has uncommitted changes: its tree is not a key, so nothing would be seeded")
    if run(["git", "ls-files", "basemind.toml"], repo, env).stdout.strip():
        sys.exit(f"{repo} tracks basemind.toml; measure a checkout that does not")


def variant_env(out: Path, variant: str) -> dict[str, str]:
    home = out / variant / "data"
    home.mkdir(parents=True)
    comms = out / variant / "comms"
    comms.mkdir()
    env = dict(os.environ)
    env.update(BASEMIND_DATA_HOME=str(home), BASEMIND_COMMS_DIR=str(comms), RUST_LOG="basemind=info")
    return env


def run_variant(binary: Path, repo: Path, out: Path, seed: bool, other_rev: str | None) -> list[Sample]:
    variant = "seed_on" if seed else "seed_off"
    env = variant_env(out, variant)
    require_clean_untracked_config(repo, env)
    worktree = out / variant / "worktree"
    run(["git", "worktree", "add", "--detach", str(worktree), "HEAD"], repo, env)
    samples: list[Sample] = []
    try:
        write_config(worktree, seed, env)
        samples.append(scan(binary, repo, env, variant, "primary"))
        samples.append(scan(binary, worktree, env, variant, "second_cold"))
        samples.append(scan(binary, worktree, env, variant, "second_warm"))
        if other_rev:
            head = run(["git", "rev-parse", "HEAD"], worktree, env).stdout.strip()
            run(["git", "checkout", "--detach", "-q", other_rev], worktree, env)
            samples.append(scan(binary, worktree, env, variant, "switch_other"))
            run(["git", "checkout", "--detach", "-q", head], worktree, env)
            samples.append(scan(binary, worktree, env, variant, "switch_back"))
    finally:
        run(["git", "worktree", "remove", "--force", str(worktree)], repo, env)
    return samples


def table(samples: list[Sample]) -> str:
    header = f"{'variant':9} {'step':13} {'wall s':>8} {'user s':>8} {'sys s':>8} {'rss MB':>8} {'files':>9}  seed plan"
    rows = [header]
    for s in samples:
        files = "" if s.files is None else str(s.files)
        rows.append(
            f"{s.variant:9} {s.step:13} {s.wall_s:8.1f} {s.user_s:8.1f} {s.sys_s:8.1f} "
            f"{s.max_rss_mb:8.0f} {files:>9}  {s.seed_plan or ''}"
        )
    return "\n".join(rows)


def check_same_files(samples: list[Sample]) -> None:
    """A seed may change time, never what is indexed."""
    by_step: dict[str, set[int]] = {}
    for s in samples:
        if s.files is not None:
            by_step.setdefault(s.step, set()).add(s.files)
    disagree = {step: counts for step, counts in by_step.items() if len(counts) > 1}
    if disagree:
        sys.exit(f"the variants indexed different file counts: {disagree}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bin", type=Path, required=True, help="the basemind binary to measure")
    parser.add_argument("--repo", type=Path, required=True, help="a git checkout to index (read only)")
    parser.add_argument("--out", type=Path, required=True, help="a new directory for data homes and results")
    parser.add_argument("--other-rev", help="a second revision, to measure the switch-and-return case")
    args = parser.parse_args()
    if args.out.exists():
        sys.exit(f"{args.out} exists; give a new directory so no earlier run is warm")
    args.out.mkdir(parents=True)
    samples: list[Sample] = []
    for seed in (False, True):
        samples.extend(run_variant(args.bin, args.repo, args.out, seed, args.other_rev))
    check_same_files(samples)
    (args.out / "results.json").write_text(json.dumps([asdict(s) for s in samples], indent=2), encoding="utf-8")
    print(table(samples))
    off = {s.step: s for s in samples if s.variant == "seed_off"}
    ceiling = off["second_cold"].wall_s - off["second_warm"].wall_s
    share = ceiling / off["second_cold"].wall_s if off["second_cold"].wall_s else 0.0
    print(f"\nupper bound of a file-map seed on the second worktree: {ceiling:.1f} s ({share:.0%} of its cold scan)")


if __name__ == "__main__":
    main()
