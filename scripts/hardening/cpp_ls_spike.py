#!/usr/bin/env python3
"""Measure the cpp_ls analysis engine on a C/C++ tree (spike #823).

An opt-in spike: nothing here is part of the basemind build, a default or `full` feature, or the
workspace. The engine under test is the published `cpp_ls` 0.6.1 binary (it embeds `cpp_parser`,
`cpp_toolchain` and `cpp_code_analysis`), driven over LSP stdio so the harness needs no compile-time
coupling to an unstable 0.x library API. Install it once, pinned:

    cargo install cpp_ls --version =0.6.1 --locked

Subcommands:

    run      --project DIR --out DIR [--cpp-ls PATH] [--max-files N] [--seed S] [--samples 60]
             Opens DIR (a directory, or one holding compile_commands.json), waits for the server to
             finish indexing, asks `textDocument/definition` for every identifier use of a seeded
             sample of the project's files, and keeps the answers that land in another project file.
             Writes edges.tsv, sample.md (SAMPLE seeded edges for manual grading) and summary.json,
             and prints index time, peak RSS of the server process, resolved cross-file edge count and
             the RSS gate verdict.
    baseline --project DIR --binary PATH --out DIR [--max-files N] [--seed S]
             Scans DIR with the in-core tree-sitter / stack-graph C and C++ resolution and collects
             its cross-file, non-name_only edges for the same seeded file sample into baseline.tsv.
    compare  --spike edges.tsv --baseline baseline.tsv
             Edge counts of both engines and their overlap, keyed (use file, use line, name, definition file).
    grade    --sample sample.md
             Precision of a hand-graded sample (`ok` / `wrong` in the last column) against the gate.

Decision gates (docs/spikes/823-cpp-ls.md): peak RSS <= 1 GiB and precision >= 95% of the 60-edge sample.
The project is only read. Standard library plus the sibling hardening modules.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import re
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import unquote, urlparse
from urllib.request import pathname2url

sys.path.insert(0, str(Path(__file__).resolve().parent))

import grade_cross_file_edges as gce  # noqa: E402
from common import MIB, Isolation, install_cleanup, log, run_cli, sample_pid, terminate_owned  # noqa: E402

SOURCE_SUFFIXES = (".c", ".h", ".cc", ".cpp", ".cxx", ".hh", ".hpp", ".hxx", ".inl", ".ipp")
SKIPPED_DIRS = frozenset({".git", "node_modules", "build", "target", ".cache", "third_party", "thirdparty"})
RSS_GATE_MIB = 1024
PRECISION_GATE = 0.95
DEFAULT_SAMPLES = 60
DEFAULT_SEED = 1
INDEX_SETTLE_SECS = 5.0
INDEX_TIMEOUT_SECS = 1800.0
REQUEST_TIMEOUT_SECS = 30.0
RSS_POLL_SECS = 0.1
SCAN_TIMEOUT_SECS = 3600
SHOWN_LINE_CHARS = 160

KEYWORDS = frozenset(
    """alignas alignof and asm auto bool break case catch char class const consteval constexpr constinit
    continue decltype default define defined delete do double else elif endif enum explicit export extern false
    float for friend goto if ifdef ifndef include inline int long mutable namespace new noexcept nullptr operator
    or pragma private protected public register return short signed sizeof static struct switch template this
    throw true try typedef typeid typename union unsigned using virtual void volatile while undef error warning
    int8_t int16_t int32_t int64_t uint8_t uint16_t uint32_t uint64_t size_t NULL""".split()
)
# Comments and literals first so an identifier inside them is consumed, then `#include` lines, then identifiers.
TOKEN = re.compile(
    r"/\*.*?\*/|//[^\n]*|\"(?:\\.|[^\"\\\n])*\"|'(?:\\.|[^'\\\n])*'|^[ \t]*#[ \t]*include[^\n]*"
    r"|(?P<id>[A-Za-z_][A-Za-z0-9_]*)",
    re.S | re.M,
)


@dataclass(frozen=True)
class Use:
    """One identifier occurrence: 0-based line and column in the file."""

    name: str
    line: int
    col: int


def identifier_uses(text: str) -> list[Use]:
    """Identifier occurrences outside comments, literals and `#include` lines, minus keywords."""
    starts = [0]
    starts.extend(m.end() for m in re.finditer(r"\n", text))
    uses: list[Use] = []
    line = 0
    for m in TOKEN.finditer(text):
        name = m.group("id")
        if name is None or name in KEYWORDS:
            continue
        while line + 1 < len(starts) and starts[line + 1] <= m.start():
            line += 1
        uses.append(Use(name, line, m.start() - starts[line]))
    return uses


def project_files(project: Path, max_files: int, rng: random.Random) -> list[str]:
    """Project-relative C/C++ files, a seeded sample of at most `max_files` (0 = all), sorted."""
    tracked = subprocess.run(  # noqa: S603, S607 - fixed argv, the project is data
        ["git", "-C", str(project), "ls-files", "-z"], capture_output=True, text=True, timeout=120, check=False
    )
    if tracked.returncode == 0 and tracked.stdout:
        rels = [p for p in tracked.stdout.split("\0") if p.endswith(SOURCE_SUFFIXES)]
    else:
        rels = []
        for base, dirs, names in os.walk(project):
            dirs[:] = [d for d in dirs if d not in SKIPPED_DIRS]
            rels.extend(str((Path(base) / n).relative_to(project)) for n in names if n.endswith(SOURCE_SUFFIXES))
    rels.sort()
    if max_files and len(rels) > max_files:
        rels = sorted(rng.sample(rels, max_files))
    return rels


def file_uri(path: Path) -> str:
    return "file://" + pathname2url(str(path))


def uri_path(uri: str) -> Path:
    return Path(unquote(urlparse(uri).path))


class LspClient:
    """A minimal JSON-RPC-over-stdio LSP client: requests, progress tracking, server requests answered null."""

    def __init__(self, argv: list[str], cwd: Path) -> None:
        self.proc = subprocess.Popen(  # noqa: S603 - argv built by this script
            argv, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        )
        self._next_id = 0
        self._lock = threading.Lock()
        self._waiters: dict[int, tuple[threading.Event, list[Any]]] = {}
        self.active_progress: set[str] = set()
        self.last_activity = time.monotonic()
        threading.Thread(target=self._read_loop, daemon=True).start()

    def _send(self, message: dict[str, Any]) -> None:
        body = json.dumps(message).encode()
        assert self.proc.stdin is not None
        self.proc.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.proc.stdin.flush()

    def _read_message(self) -> dict[str, Any] | None:
        stream = self.proc.stdout
        assert stream is not None
        length = 0
        while True:
            line = stream.readline()
            if not line:
                return None
            line = line.strip()
            if not line:
                break
            if line.lower().startswith(b"content-length:"):
                length = int(line.split(b":", 1)[1])
        return json.loads(stream.read(length))

    def _read_loop(self) -> None:
        while (message := self._read_message()) is not None:
            self.last_activity = time.monotonic()
            method, ident = message.get("method"), message.get("id")
            if method and ident is not None:
                self._send({"jsonrpc": "2.0", "id": ident, "result": None})
            elif method == "$/progress":
                self._track_progress(message.get("params") or {})
            elif ident is not None and ident in self._waiters:
                event, slot = self._waiters.pop(ident)
                slot.append(message)
                event.set()

    def _track_progress(self, params: dict[str, Any]) -> None:
        token, kind = str(params.get("token")), (params.get("value") or {}).get("kind")
        if kind == "begin":
            self.active_progress.add(token)
        elif kind == "end":
            self.active_progress.discard(token)

    def request(self, method: str, params: dict[str, Any], timeout: float = REQUEST_TIMEOUT_SECS) -> Any:
        with self._lock:
            self._next_id += 1
            ident = self._next_id
            event: threading.Event = threading.Event()
            slot: list[Any] = []
            self._waiters[ident] = (event, slot)
            self._send({"jsonrpc": "2.0", "id": ident, "method": method, "params": params})
        if not event.wait(timeout):
            self._waiters.pop(ident, None)
            raise TimeoutError(f"{method} timed out after {timeout}s")
        return slot[0].get("result")

    def notify(self, method: str, params: dict[str, Any]) -> None:
        with self._lock:
            self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def shutdown(self) -> None:
        try:
            self.request("shutdown", {}, timeout=10)
            self.notify("exit", {})
            self.proc.wait(timeout=10)
        except (TimeoutError, OSError, subprocess.TimeoutExpired):
            self.proc.kill()


@dataclass
class RssMeter:
    """Polls the server's resident set and keeps the maximum, in bytes."""

    pid: int
    peak: int = 0
    _stop: threading.Event = field(default_factory=threading.Event)

    def start(self) -> None:
        threading.Thread(target=self._poll, daemon=True).start()

    def _poll(self) -> None:
        while not self._stop.is_set():
            sample = sample_pid(self.pid)
            if sample is not None:
                self.peak = max(self.peak, sample.rss)
            self._stop.wait(RSS_POLL_SECS)

    def stop(self) -> int:
        self._stop.set()
        return self.peak


def wait_for_index(client: LspClient, timeout: float) -> bool:
    """True once no progress token has been open and the server has been quiet for the settle window."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        quiet = time.monotonic() - client.last_activity
        if not client.active_progress and quiet >= INDEX_SETTLE_SECS:
            return True
        time.sleep(0.2)
    return False


def definition_targets(result: Any) -> list[tuple[Path, int]]:
    """`(path, 0-based line)` of every location a definition answer names (Location, Location[] or LocationLink[])."""
    items = result if isinstance(result, list) else [result] if result else []
    targets = []
    for item in items:
        uri = item.get("uri") or item.get("targetUri")
        rng = item.get("range") or item.get("targetSelectionRange") or {}
        if uri:
            targets.append((uri_path(uri), int((rng.get("start") or {}).get("line", 0))))
    return targets


def collect_edges(
    client: LspClient, project: Path, rels: list[str], per_file_cap: int
) -> tuple[list[dict[str, Any]], int, int]:
    """Cross-file edges for every identifier use; also the number of uses asked and answered."""
    edges: list[dict[str, Any]] = []
    asked = answered = 0
    root = project.resolve()
    for rel in rels:
        path = root / rel
        try:
            text = path.read_text(errors="replace")
        except OSError:
            continue
        uri = file_uri(path)
        client.notify(
            "textDocument/didOpen",
            {"textDocument": {"uri": uri, "languageId": "cpp", "version": 1, "text": text}},
        )
        uses = identifier_uses(text)
        for use in uses[:per_file_cap] if per_file_cap else uses:
            asked += 1
            try:
                result = client.request(
                    "textDocument/definition",
                    {"textDocument": {"uri": uri}, "position": {"line": use.line, "character": use.col}},
                )
            except TimeoutError:
                continue
            targets = definition_targets(result)
            answered += bool(targets)
            for target, def_line in targets:
                try:
                    def_rel = str(target.resolve().relative_to(root))
                except ValueError:
                    continue
                if def_rel != rel:
                    edges.append(
                        {
                            "name": use.name,
                            "use_path": rel,
                            "use_line": use.line + 1,
                            "def_path": def_rel,
                            "def_line": def_line + 1,
                        }
                    )
        client.notify("textDocument/didClose", {"textDocument": {"uri": uri}})
    return edges, asked, answered


def write_tsv(path: Path, edges: list[dict[str, Any]]) -> None:
    keys = ("use_path", "use_line", "name", "def_path", "def_line")
    path.write_text("".join("\t".join(str(e[k]) for k in keys) + "\n" for e in edges))


def read_tsv(path: Path) -> list[dict[str, Any]]:
    keys = ("use_path", "use_line", "name", "def_path", "def_line")
    return [dict(zip(keys, line.split("\t"), strict=True)) for line in path.read_text().splitlines() if line]


def render_sample(project: Path, edges: list[dict[str, Any]]) -> str:
    """The grading table of gce.render, with the engine's `resolution` column fixed to cpp_ls."""
    rows = [
        {**e, "resolution": "cpp_ls", "use_line": int(e["use_line"]), "def_line": int(e["def_line"])} for e in edges
    ]
    return gce.render(project, "cpp (cpp_ls)", rows)


def cmd_run(args: argparse.Namespace) -> int:
    project = args.project.resolve()
    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    rng = random.Random(args.seed)  # noqa: S311 - a reproducible sample, not a secret
    rels = project_files(project, args.max_files, rng)
    if not rels:
        log(f"no C/C++ files under {project}")
        return 1
    client = LspClient([args.cpp_ls, "--log-level", "error"], project)
    meter = RssMeter(client.proc.pid)
    meter.start()
    started = time.monotonic()
    client.request(
        "initialize",
        {
            "processId": os.getpid(),
            "rootUri": file_uri(project),
            "workspaceFolders": [{"uri": file_uri(project), "name": project.name}],
            "capabilities": {"window": {"workDoneProgress": True}},
        },
        timeout=300,
    )
    client.notify("initialized", {})
    indexed = wait_for_index(client, args.index_timeout)
    index_secs = time.monotonic() - started
    query_started = time.monotonic()
    edges, asked, answered = collect_edges(client, project, rels, args.max_uses_per_file)
    query_secs = time.monotonic() - query_started
    client.shutdown()
    peak_mib = meter.stop() / MIB
    write_tsv(out / "edges.tsv", edges)
    sampler = random.Random(args.seed)  # noqa: S311
    sample = sampler.sample(edges, min(args.samples, len(edges)))
    (out / "sample.md").write_text(render_sample(project, sample))
    summary = {
        "engine": "cpp_ls",
        "project": str(project),
        "files": len(rels),
        "index_ready": indexed,
        "index_secs": round(index_secs, 2),
        "query_secs": round(query_secs, 2),
        "peak_rss_mib": round(peak_mib, 1),
        "uses_asked": asked,
        "uses_answered": answered,
        "cross_file_edges": len(edges),
        "sampled": len(sample),
        "rss_gate_mib": RSS_GATE_MIB,
        "rss_gate": "PASS" if peak_mib <= RSS_GATE_MIB else "FAIL",
    }
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    for key, value in summary.items():
        print(f"{key}={value}")
    if not indexed:
        log("indexing did not settle before the timeout; index_secs is a lower bound")
    log(f"grade {out / 'sample.md'}, then: cpp_ls_spike.py grade --sample {out / 'sample.md'}")
    return 0


def cmd_baseline(args: argparse.Namespace) -> int:
    project = args.project.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    rng = random.Random(args.seed)  # noqa: S311
    rels = project_files(project, args.max_files, rng)
    iso = Isolation("cpp-ls-baseline")

    def cleanup() -> None:
        terminate_owned(iso.root)
        iso.cleanup()

    install_cleanup(cleanup)
    binary = iso.stage_binary(args.binary.resolve())
    env = iso.env()
    started = time.monotonic()
    scan = run_cli(binary, ["scan"], project, env, timeout=SCAN_TIMEOUT_SECS)
    if scan.returncode != 0:
        log(f"scan failed: {scan.stderr[-400:]}")
        return 1
    scan_secs = time.monotonic() - started
    edges: list[dict[str, Any]] = []
    for rel in rels:
        for name, line in gce.declared(gce.query(binary, project, env, "code", "outline", rel)):
            refs = gce.query(binary, project, env, "code", "refs", name, "--path", rel, "--line", str(line))
            edges.extend(gce.cross_file_edges(refs, rel, line, name))
    write_tsv(args.out / "baseline.tsv", edges)
    print(f"engine=in-core\nfiles={len(rels)}\nscan_secs={scan_secs:.2f}\ncross_file_edges={len(edges)}")
    return 0


def edge_key(edge: dict[str, Any]) -> tuple[str, int, str, str]:
    return (edge["use_path"], int(edge["use_line"]), edge["name"], edge["def_path"])


def cmd_compare(args: argparse.Namespace) -> int:
    spike = {edge_key(e) for e in read_tsv(args.spike)}
    base = {edge_key(e) for e in read_tsv(args.baseline)}
    both = spike & base
    print(f"cpp_ls_edges={len(spike)}\nin_core_edges={len(base)}\nboth={len(both)}")
    print(f"only_cpp_ls={len(spike - base)}\nonly_in_core={len(base - spike)}")
    print(f"cpp_ls_over_in_core={len(spike) / len(base):.2f}" if base else "cpp_ls_over_in_core=n/a")
    print(
        "note: in-core edges come from declared-symbol queries, cpp_ls edges from every identifier use; "
        "compare the overlap and grade the only_* sides by hand, not the raw ratio alone."
    )
    return 0


def cmd_grade(args: argparse.Namespace) -> int:
    ok = wrong = 0
    for line in args.sample.read_text().splitlines():
        if not line.startswith("| ") or line.startswith("| #") or line.startswith("|--"):
            continue
        grade = line.rstrip().rstrip("|").rsplit("|", 1)[-1].strip().lower()
        ok += grade == "ok"
        wrong += grade == "wrong"
    graded = ok + wrong
    if not graded:
        log("no graded rows: fill the last column with ok or wrong")
        return 2
    precision = ok / graded
    verdict = "PASS" if graded >= DEFAULT_SAMPLES and precision >= PRECISION_GATE else "FAIL"
    print(f"graded={graded}\nok={ok}\nwrong={wrong}\nprecision={precision:.3f}\nprecision_gate={verdict}")
    if graded < DEFAULT_SAMPLES:
        log(f"only {graded} of {DEFAULT_SAMPLES} rows graded; the gate needs the full sample")
    return 0 if verdict == "PASS" else 1


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="command", required=True)
    run = sub.add_parser("run")
    run.add_argument("--project", type=Path, required=True)
    run.add_argument("--out", type=Path, required=True)
    run.add_argument("--cpp-ls", default="cpp_ls")
    run.add_argument("--max-files", type=int, default=0)
    run.add_argument("--max-uses-per-file", type=int, default=0)
    run.add_argument("--seed", type=int, default=DEFAULT_SEED)
    run.add_argument("--samples", type=int, default=DEFAULT_SAMPLES)
    run.add_argument("--index-timeout", type=float, default=INDEX_TIMEOUT_SECS)
    run.set_defaults(func=cmd_run)
    base = sub.add_parser("baseline")
    base.add_argument("--project", type=Path, required=True)
    base.add_argument("--binary", type=Path, required=True)
    base.add_argument("--out", type=Path, required=True)
    base.add_argument("--max-files", type=int, default=0)
    base.add_argument("--seed", type=int, default=DEFAULT_SEED)
    base.set_defaults(func=cmd_baseline)
    cmp_ = sub.add_parser("compare")
    cmp_.add_argument("--spike", type=Path, required=True)
    cmp_.add_argument("--baseline", type=Path, required=True)
    cmp_.set_defaults(func=cmd_compare)
    grade = sub.add_parser("grade")
    grade.add_argument("--sample", type=Path, required=True)
    grade.set_defaults(func=cmd_grade)
    args = ap.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
