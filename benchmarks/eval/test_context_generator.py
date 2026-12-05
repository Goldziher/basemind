"""Tests for `gen_context.py`: `python3 -m unittest discover benchmarks/eval`.

A throwaway repository with a known set of definitions is built once; the expected tasks are worked
out by hand. `rust_gold` is built offline from the cargo cache on first use (set
`BASEMIND_EVAL_RUST_GOLD` to reuse a binary).
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).parent

WIDGET = """pub struct Widget;

/// Builds one.
pub fn make_widget() -> Widget {
    Widget
}

pub fn make_widget_pair() -> (Widget, Widget) {
    (make_widget(), make_widget())
}

pub fn fmt() -> u8 {
    1
}
"""
RUN = """use crate::widget::make_widget;

fn run_all() -> usize {
    let w = make_widget();
    drop(w);
    1
}

fn fmt() -> u8 {
    2
}
"""
BUDGETS = [500, 1500, 6000]


def git(repo: Path, *args: str) -> str:
    env = {
        **os.environ,
        "GIT_AUTHOR_NAME": "t",
        "GIT_AUTHOR_EMAIL": "t@e.x",
        "GIT_COMMITTER_NAME": "t",
        "GIT_COMMITTER_EMAIL": "t@e.x",
    }
    return subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True, text=True, env=env).stdout


class ContextGenerator(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._tmp = tempfile.TemporaryDirectory()
        cls.repo = Path(cls._tmp.name) / "repo"
        (cls.repo / "src").mkdir(parents=True)
        git(cls.repo, "init", "-q")
        git(cls.repo, "config", "commit.gpgsign", "false")
        (cls.repo / "src/widget.rs").write_text(WIDGET)
        (cls.repo / "src/run.rs").write_text(RUN)
        git(cls.repo, "add", "-A")
        git(cls.repo, "commit", "-qm", "fixture")

    @classmethod
    def tearDownClass(cls) -> None:
        cls._tmp.cleanup()

    def run_gen(self, *args: str) -> subprocess.CompletedProcess:
        cmd = [sys.executable, str(HERE / "gen_context.py"), "--repo", str(self.repo), "--seed", "1", *args]
        return subprocess.run(cmd, capture_output=True, text=True, check=False)

    def gen(self, *args: str) -> list[dict]:
        proc = self.run_gen("--n", "40", *args)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout, self.run_gen("--n", "40", *args).stdout, "output must be deterministic")
        return [json.loads(line) for line in proc.stdout.splitlines()]

    def by_symbol(self, tasks: list[dict], symbol: str) -> list[dict]:
        return sorted((t for t in tasks if t["args"]["symbol"] == symbol), key=lambda t: t["args"]["token_budget"])

    def test_one_task_per_unique_definition_and_budget(self) -> None:
        tasks = self.gen()
        # `fmt` is defined in two files and is shorter than five letters: only names defined once,
        # of five letters or more, seed a task.
        self.assertEqual(sorted({t["args"]["symbol"] for t in tasks}), ["make_widget", "make_widget_pair", "run_all"])
        self.assertEqual(len(tasks), 9)
        self.assertEqual(len({t["id"] for t in tasks}), 9)
        self.assertEqual(tasks[0]["id"], "context-0000")
        for symbol in ("make_widget", "make_widget_pair", "run_all"):
            self.assertEqual([t["args"]["token_budget"] for t in self.by_symbol(tasks, symbol)], BUDGETS)
        for t in tasks:
            self.assertEqual((t["mode"], t["scoring"]), ("context", "set"))
            self.assertEqual(t["meta"]["token_budget"], t["args"]["token_budget"])

    def test_gold_is_the_definition_line_and_slack_spans_the_doc_comment(self) -> None:
        tasks = self.gen()
        for t in self.by_symbol(tasks, "make_widget"):
            self.assertEqual(t["gold"], ["src/widget.rs:4"])
            self.assertEqual(t["line_slack"], 2, "the doc comment sits one line above the definition")
        for t in self.by_symbol(tasks, "run_all"):
            self.assertEqual((t["gold"], t["line_slack"]), (["src/run.rs:3"], 1))

    def test_the_budgets_option_sets_the_tasks_per_definition(self) -> None:
        tasks = self.gen("--budgets", "800")
        self.assertEqual(len(tasks), 3)
        self.assertEqual({t["args"]["token_budget"] for t in tasks}, {800})

    def test_the_baseline_sequence_reaches_the_definition_it_is_scored_against(self) -> None:
        for t in self.by_symbol(self.gen(), "make_widget"):
            self.assertEqual(t["baseline"]["items"], "grep_lines")
            output = ""
            for cmd in t["baseline"]["grep"]:
                proc = subprocess.run(
                    ["sh", "-c", cmd], cwd=self.repo, stdin=subprocess.DEVNULL, capture_output=True, text=True
                )
                self.assertIn(proc.returncode, (0, 1), f"{cmd}: {proc.stderr}")
                output += proc.stdout
            self.assertIn("pub fn make_widget() -> Widget {", output)

    def test_a_non_rust_extension_is_refused(self) -> None:
        proc = self.run_gen("--ext", "py")
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("--ext must be rs", proc.stderr)


if __name__ == "__main__":
    unittest.main()
