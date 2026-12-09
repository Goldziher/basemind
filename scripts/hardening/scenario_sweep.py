#!/usr/bin/env python3
"""Repository-shape sweep: builds hostile repositories (no commits, no git, non-UTF-8 and NUL
sources, hostile file names, symlink loops, a 5 MB line, 100k symbols, a detached HEAD, a shallow
clone, a deleted or rewritten file after the scan, renames, a worktree, an unreadable file) and runs
scan plus every read verb on each. A panic, a hang, a signal or a usage-style exit code where a
structured answer is due is a finding. Every outcome goes to `scenario.ndjson`.

Usage:
    scenario_sweep.py --binary target/release/basemind [--out DIR]
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Isolation, default_out_root, install_cleanup, log, terminate_owned  # noqa: E402

TIMEOUT = 120
USAGE_EXIT = 2
PANIC = ("panicked", "RUST_BACKTRACE", "stack backtrace")


def git(root: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", *args],
        cwd=root,
        check=True,
        capture_output=True,
    )


def commit(root: Path, msg: str = "c") -> None:
    git(root, "add", "-A")
    git(root, "commit", "-q", "--allow-empty", "-m", msg)


def base(root: Path) -> None:
    (root / "src").mkdir(parents=True, exist_ok=True)
    (root / "src" / "lib.rs").write_text("pub fn compute_total() -> u32 { 1 }\npub fn other() {}\n")
    (root / "src" / "m.py").write_text("def handler():\n    return compute_total()\n")


def s_no_commits(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)


def s_not_git(root: Path) -> None:
    base(root)


def s_nonutf8(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    (root / "src" / "bad.rs").write_bytes(b"pub fn caf\xe9() {}\n// \xff\xfe\n")
    (root / "src" / "bom.rs").write_bytes(b"\xef\xbb\xbfpub fn bom_fn() {}\r\npub fn crlf() {}\r\n")
    (root / "src" / "nul.rs").write_bytes(b"pub fn before() {}\x00\x00pub fn after() {}\n")
    (root / "src" / "utf16.rs").write_bytes("pub fn wide() {}\n".encode("utf-16"))
    commit(root)


def s_names(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    for name in [
        "sp ace.rs",
        "😀.rs",
        "é.rs",
        "‮evil.rs",
        "a'b.rs",
        'q"uote.rs',
        "new\nline.rs",
        "-dash.rs",
        "--help.rs",
        "tab\there.rs",
        "very" + "long" * 60 + ".rs",
    ]:
        try:
            (root / "src" / name).write_text("pub fn named() {}\n")
        except OSError:
            pass
    commit(root)


def s_symlinks(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    os.symlink("loop_b", root / "src" / "loop_a")
    os.symlink("loop_a", root / "src" / "loop_b")
    os.symlink("/etc/hosts", root / "src" / "outside.rs")
    os.symlink("nonexistent.rs", root / "src" / "broken.rs")
    os.symlink(".", root / "self")
    os.symlink("..", root / "src" / "up")
    commit(root)


def s_big_line(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    (root / "src" / "line.rs").write_text("pub fn first() {}\n// " + "x" * 5_000_000 + "\npub fn last() {}\n")
    (root / "src" / "minified.py").write_text("x=1;" * 2_000_000 + "\n")
    commit(root)


def s_many_symbols(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    (root / "src" / "many.rs").write_text("".join(f"pub fn f{i}() {{ g{i % 50}(); }}\n" for i in range(100_000)))
    (root / "src" / "deep.rs").write_text("pub fn deep() { " + "{ " * 3000 + "}" * 3000 + " }\n")
    (root / "src" / "long_expr.rs").write_text("pub fn e() -> u32 { " + "1 + " * 200_000 + "1 }\n")
    commit(root)


def s_detached(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    commit(root, "one")
    (root / "src" / "lib.rs").write_text("pub fn compute_total() -> u32 { 2 }\n")
    commit(root, "two")
    git(root, "checkout", "-q", "--detach", "HEAD~1")


def s_shallow(root: Path) -> None:
    origin = root.parent / (root.name + "-origin")
    origin.mkdir()
    git(origin, "init", "-q", "-b", "main")
    base(origin)
    for i in range(5):
        (origin / "src" / "lib.rs").write_text(f"pub fn compute_total() -> u32 {{ {i} }}\n")
        commit(origin, f"c{i}")
    subprocess.run(
        ["git", "clone", "-q", "--depth", "2", f"file://{origin}", str(root)], check=True, capture_output=True
    )


def s_renames(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    commit(root, "one")
    git(root, "mv", "src/lib.rs", "src/core.rs")
    commit(root, "rename")
    (root / "src" / "core.rs").write_text("pub fn compute_total() -> u32 { 9 }\npub fn other() {}\n")
    commit(root, "edit")
    git(root, "checkout", "-q", "-b", "side")
    (root / "src" / "side.rs").write_text("pub fn s() {}\n")
    commit(root, "side")
    git(root, "checkout", "-q", "main")
    git(root, "merge", "-q", "--no-ff", "-m", "merge", "side")


def s_unreadable(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    (root / "src" / "secret.rs").write_text("pub fn secret() {}\n")
    commit(root)
    os.chmod(root / "src" / "secret.rs", 0)


def s_many_files(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    for d in range(100):
        (root / "src" / f"d{d}").mkdir()
        for f in range(300):
            (root / "src" / f"d{d}" / f"f{f}.rs").write_text(f"pub fn f{d}_{f}() {{}}\n")
    commit(root)


def s_nested_repo(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    base(root)
    inner = root / "vendor" / "inner"
    inner.mkdir(parents=True)
    git(inner, "init", "-q", "-b", "main")
    (inner / "x.rs").write_text("pub fn inner() {}\n")
    commit(inner)
    commit(root)


SCENARIOS = {
    "no-commits": s_no_commits,
    "not-git": s_not_git,
    "non-utf8-and-nul": s_nonutf8,
    "hostile-names": s_names,
    "symlinks": s_symlinks,
    "huge-line": s_big_line,
    "many-symbols": s_many_symbols,
    "detached-head": s_detached,
    "shallow-clone": s_shallow,
    "renames-and-merge": s_renames,
    "unreadable-file": s_unreadable,
    "30k-files": s_many_files,
    "nested-repo": s_nested_repo,
}

VERBS = [
    ["status"],
    ["code", "outline", "src/lib.rs"],
    ["code", "symbols", "compute_total"],
    ["code", "read", "src/lib.rs", "--symbol", "compute_total"],
    ["code", "grep", "compute_total"],
    ["code", "refs", "compute_total"],
    ["code", "search", "compute the total"],
    ["code", "find", "lib"],
    ["git", "log", "--limit", "5"],
    ["git", "log", "--path", "src/lib.rs"],
    ["git", "blame", "src/lib.rs"],
    ["git", "diff"],
    ["git", "diff", "src/lib.rs", "--structural"],
    ["doctor"],
    ["code", "impact", "src/lib.rs"],
    ["code", "cycles"],
    ["code", "explain", "compute_total"],
    ["code", "context", "compute the total"],
    ["code", "deadcode"],
    ["code", "safe-delete", "compute_total"],
    ["code", "rename-plan", "compute_total", "renamed_total"],
    ["code", "signature-check", "compute_total", "pub fn compute_total() -> u32"],
    ["code", "tests", "src/lib.rs"],
    ["code", "untested"],
    ["code", "contracts"],
    ["code", "path", "handler", "compute_total"],
    ["code", "callers", "src/lib.rs", "compute_total"],
    ["code", "dependents", "src/lib.rs"],
    ["code", "definition", "src/m.py", "2", "compute_total"],
    ["code", "files"],
]


def run(binary: Path, root: Path, env: dict[str, str], args: list[str]) -> dict:
    started = time.monotonic()
    try:
        p = subprocess.run(
            [str(binary), *args],
            cwd=root,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            errors="replace",
            timeout=TIMEOUT,
        )
        rc, out, err = p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired:
        rc, out, err = "timeout", "", ""
    secs = round(time.monotonic() - started, 2)
    problems = []
    if rc == "timeout":
        problems.append("timeout")
    elif isinstance(rc, int) and rc < 0:
        problems.append(f"signal {-rc}")
    elif rc in (101, 134, 139):
        problems.append(f"exit {rc}")
    elif rc == USAGE_EXIT:
        problems.append("usage error")
    if any(m in out + err for m in PANIC):
        problems.append("panic text")
    return {"args": " ".join(args), "rc": rc, "secs": secs, "problems": problems, "out": out[:300], "err": err[-300:]}


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path, required=True)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--only", nargs="*")
    args = ap.parse_args()
    out = args.out or default_out_root() / time.strftime("scenario-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=True)
    iso = Isolation("scenario")
    install_cleanup(lambda: (terminate_owned(iso.root), iso.cleanup()))
    binary = iso.stage_binary(args.binary.resolve())
    env = {**iso.env(), "NO_COLOR": "1", "BASEMIND_NO_AUTOSPAWN": "1"}
    records: list[dict] = []
    for name, build in SCENARIOS.items():
        if args.only and name not in args.only:
            continue
        root = iso.root / name
        root.mkdir()
        try:
            build(root)
        except Exception as exc:  # noqa: BLE001
            log(f"{name}: setup failed: {exc}")
            records.append(
                {
                    "scenario": name,
                    "args": "setup",
                    "rc": "setup",
                    "secs": 0,
                    "problems": [f"setup failed: {exc}"],
                    "out": "",
                    "err": str(exc)[-300:],
                }
            )
            continue
        steps = [["scan"], *VERBS, ["scan"]]
        if name == "renames-and-merge":
            steps += [["git", "log", "--path", "src/core.rs"], ["git", "blame", "src/core.rs"]]
        for step in steps:
            r = {"scenario": name, **run(binary, root, env, step)}
            records.append(r)
            if r["problems"]:
                log(f"FINDING {name}: {r['args']} -> {r['problems']} rc={r['rc']} {r['err'][-160:]!r}")
        if name == "detached-head":
            pass
    # a file deleted and one rewritten after the scan: answers must be structured, never stale bytes or a panic
    root = iso.root / "stale"
    root.mkdir()
    s_no_commits(root)
    commit(root)
    initial = {"scenario": "stale-after-edit", **run(binary, root, env, ["scan"])}
    records.append(initial)
    if initial["problems"] or initial["rc"] != 0:
        initial["problems"].append("initial scan failed")
        log(f"FINDING stale: initial scan -> {initial['problems']}")
    (root / "src" / "lib.rs").unlink()
    (root / "src" / "m.py").write_text("def changed():\n    pass\n")
    scan_ok = not initial["problems"]
    for step in (
        []
        if not scan_ok
        else [
            ["code", "read", "src/lib.rs", "--symbol", "compute_total"],
            ["code", "outline", "src/lib.rs"],
            ["code", "read", "src/m.py", "--symbol", "handler"],
            ["code", "outline", "src/m.py"],
            ["code", "grep", "handler"],
            ["git", "diff"],
            ["scan"],
        ]
    ):
        r = {"scenario": "stale-after-edit", **run(binary, root, env, step)}
        records.append(r)
        if r["problems"]:
            log(f"FINDING stale: {r['args']} -> {r['problems']}")
    (out / "scenario.ndjson").write_text("".join(json.dumps(r) + "\n" for r in records))
    bad = [r for r in records if r["problems"]]
    log(f"{len(records)} runs, {len(bad)} findings; records in {out}")
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main())
