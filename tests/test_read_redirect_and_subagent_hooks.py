"""Exercise the opt-in Read redirect of the PreToolUse guard and the SubagentStart hook."""

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOOKS = ROOT / "plugin/.ai-rulez/hooks"
GUARD = HOOKS / "pre-tool-guard"
SUBAGENT_START = HOOKS / "subagent-start"
MANIFESTS = ("plugin/.ai-rulez/hooks/hooks.json", "plugin/hooks/hooks.json", "hooks/hooks.json")
LONG_FILE = "line\n" * 200


class HookCase(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.tmp = temporary.name
        # The system commands the hooks need, and no jq: they must not depend on one.
        self.bin = Path(self.tmp) / "bin"
        self.bin.mkdir()
        for command in ("awk", "basename", "cat", "dirname", "git", "grep", "id", "ls", "mkdir", "tr"):
            if shutil.which(command) is not None:
                (self.bin / command).symlink_to(shutil.which(command))
        self.private = Path(self.tmp) / f"basemind-{os.getuid()}"
        self.private.mkdir(mode=0o700)
        self.private.chmod(0o700)
        self.repo = Path(self.tmp) / "repo"
        (self.repo / "src").mkdir(parents=True)

    def mark_indexed(self, session: str) -> None:
        (self.private / "indexed").mkdir(exist_ok=True)
        (self.private / "indexed" / session).touch()

    def run_hook(self, hook: Path, payload: dict, **env: str) -> str:
        return subprocess.run(
            ["/bin/bash", str(hook)],
            input=json.dumps(payload),
            env={**os.environ, "PATH": str(self.bin), "TMPDIR": self.tmp, "XDG_RUNTIME_DIR": "", **env},
            capture_output=True,
            text=True,
            timeout=15,
            check=True,
        ).stdout

    def counters(self) -> list[str]:
        counter = self.private / "counters" / "read-redirect"
        return counter.read_text().split() if counter.exists() else []


class ReadRedirectTests(HookCase):
    def read(self, tool_input: dict, mode: str = "redirect-read", session: str = "s") -> str:
        payload = {"session_id": session, "tool_name": "Read", "cwd": str(self.repo), "tool_input": tool_input}
        return self.run_hook(GUARD, payload, BASEMIND_GUARD=mode)

    def write(self, name: str, content: str = LONG_FILE) -> Path:
        path = self.repo / name
        path.write_text(content)
        return path

    def test_a_whole_file_read_of_an_indexed_code_file_is_denied_with_the_verb_calls(self) -> None:
        self.mark_indexed("s")
        path = self.write("src/lib.rs")
        decision = json.loads(self.read({"file_path": str(path)}))["hookSpecificOutput"]
        self.assertEqual(decision["permissionDecision"], "deny")
        reason = decision["permissionDecisionReason"]
        self.assertIn('code_outline {"path":"src/lib.rs"}', reason)
        self.assertIn('code_read {"path":"src/lib.rs"', reason)
        self.assertEqual(self.counters(), ["redirected"])

    def test_a_ranged_read_is_allowed_and_counted(self) -> None:
        self.mark_indexed("s")
        path = self.write("src/lib.rs")
        for index, ranged in enumerate(({"offset": 10}, {"limit": 20}, {"offset": 1, "limit": 20})):
            with self.subTest(ranged=ranged):
                self.assertEqual(self.read({"file_path": str(path), **ranged}), "")
                self.assertEqual(self.counters(), ["allowed"] * (index + 1))

    def test_reads_the_index_does_not_cover_are_allowed_and_counted(self) -> None:
        self.mark_indexed("s")
        cases = {
            "README.md": LONG_FILE,
            "Cargo.toml": LONG_FILE,
            "src/small.rs": "fn main() {}\n",
        }
        for name, content in cases.items():
            with self.subTest(name=name):
                self.assertEqual(self.read({"file_path": str(self.write(name, content))}), "")
        self.assertEqual(self.counters(), ["allowed"] * len(cases))

    def test_a_file_outside_the_repository_or_missing_is_left_alone(self) -> None:
        self.mark_indexed("s")
        outside = Path(self.tmp) / "outside.rs"
        outside.write_text(LONG_FILE)
        self.assertEqual(self.read({"file_path": str(outside)}), "")
        self.assertEqual(self.read({"file_path": str(self.repo / "src" / "missing.rs")}), "")
        self.assertEqual(self.counters(), [])

    def test_without_an_index_verdict_the_read_is_allowed_and_nothing_is_counted(self) -> None:
        path = self.write("src/lib.rs")
        self.assertEqual(self.read({"file_path": str(path)}), "")
        self.assertEqual(self.counters(), [])

    def test_the_redirect_is_opt_in(self) -> None:
        self.mark_indexed("s")
        path = self.write("src/lib.rs")
        for mode in ("nudge", "redirect", "off"):
            with self.subTest(mode=mode):
                self.assertEqual(self.read({"file_path": str(path)}, mode=mode), "")
        self.assertEqual(self.counters(), [])

    def test_the_line_threshold_is_configurable(self) -> None:
        self.mark_indexed("s")
        path = self.write("src/lib.rs", "line\n" * 10)
        payload = {
            "session_id": "s",
            "tool_name": "Read",
            "cwd": str(self.repo),
            "tool_input": {"file_path": str(path)},
        }
        out = self.run_hook(GUARD, payload, BASEMIND_GUARD="redirect-read", BASEMIND_GUARD_READ_MIN_LINES="5")
        self.assertEqual(json.loads(out)["hookSpecificOutput"]["permissionDecision"], "deny")

    def test_redirect_read_keeps_the_search_nudges_advisory(self) -> None:
        self.mark_indexed("s")
        payload = {"session_id": "s", "tool_name": "Grep", "cwd": str(self.repo), "tool_input": {"pattern": "x"}}
        decision = json.loads(self.run_hook(GUARD, payload, BASEMIND_GUARD="redirect-read"))["hookSpecificOutput"]
        self.assertNotIn("permissionDecision", decision)
        self.assertIn("code_grep", decision["additionalContext"])

    def test_the_manifests_route_read_to_the_guard(self) -> None:
        for manifest in MANIFESTS:
            entries = json.loads((ROOT / manifest).read_text())["hooks"]["PreToolUse"]
            guard = [entry for entry in entries if "pre-tool-guard" in entry["hooks"][0]["command"]]
            self.assertIn("Read", guard[0]["matcher"].split("|"), manifest)


class SubagentStartTests(HookCase):
    def start(self, payload: dict, **env: str) -> str:
        return self.run_hook(SUBAGENT_START, payload, **env)

    def test_an_indexed_session_gets_the_tool_swap_guidance(self) -> None:
        self.mark_indexed("s")
        out = self.start({"session_id": "s", "hook_event_name": "SubagentStart", "agent_id": "a1"})
        output = json.loads(out)["hookSpecificOutput"]
        self.assertEqual(output["hookEventName"], "SubagentStart")
        for call in ("code_outline", "code_read", "code_grep", "code_refs", "find_files"):
            self.assertIn(call, output["additionalContext"])

    def test_it_stays_silent_when_the_index_is_unavailable(self) -> None:
        self.assertEqual(self.start({"session_id": "unindexed"}), "")
        self.assertEqual(self.start({"session_id": "unindexed"}, XDG_RUNTIME_DIR="/nonexistent"), "")

    def test_it_stays_silent_without_a_session_or_input(self) -> None:
        self.mark_indexed("s")
        self.assertEqual(self.start({"agent_id": "a1"}), "")
        self.assertEqual(self.run_hook(SUBAGENT_START, {}), "")

    def test_it_is_silenced_by_guard_off(self) -> None:
        self.mark_indexed("s")
        self.assertEqual(self.start({"session_id": "s"}, BASEMIND_GUARD="off"), "")

    def test_the_manifests_register_it(self) -> None:
        for manifest in MANIFESTS:
            entries = json.loads((ROOT / manifest).read_text())["hooks"]["SubagentStart"]
            self.assertIn("subagent-start", entries[0]["hooks"][0]["command"], manifest)

    def test_it_ships_wherever_the_hook_scripts_do(self) -> None:
        for directory in ("plugin/.ai-rulez/hooks", "plugin/hooks", "hooks"):
            script = ROOT / directory / "subagent-start"
            self.assertTrue(script.is_file(), directory)
            self.assertTrue(os.access(script, os.X_OK), directory)


if __name__ == "__main__":
    unittest.main()
