"""Exercise the agent-as PreToolUse hook and the announcing inbox-notify hook against a stub launcher."""

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOOKS = ROOT / "plugin/.ai-rulez/hooks"
NAME = "session-1a2b3c4d"

INBOX = {
    "messages": [
        {
            "id": "t-abcdef.3",
            "subject": "auth refactor",
            "from": "claude-basemind-0a1b2c",
            "ts_micros": 1,
            "body": "",
            "body_bytes": 120,
        },
        {
            "id": "t-abcdef.4",
            "subject": "auth refactor",
            "from": "cursor-basemind-9f8e7d.perf",
            "ts_micros": 2,
            "body": "",
            "body_bytes": 7,
        },
    ],
    "more": False,
    "notices": [],
}

# The CLI starting the daemon the way `comms daemon` is started (a session of its own, stdio
# detached), then hanging. Until the CLI exits, the daemon is a direct child of the command the hook
# runs.
DAEMON_SPAWNING_CLI = """import os, sys, time
if os.fork() == 0:
    os.setsid()
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)
    with open(sys.argv[1] + ".tmp", "w") as out:
        out.write(str(os.getpid()))
    os.rename(sys.argv[1] + ".tmp", sys.argv[1])
    time.sleep(60)
    os._exit(0)
time.sleep(60)
"""

# Records its arguments and stdin, then answers like the CLI: `hook name`, `hook pre-tool-use` or `inbox`.
LAUNCHER = """[ -n "${SPAWN_DAEMON:-}" ] && exec "$PYTHON" -c "$DAEMON_SPAWNING_CLI" "$HOME/daemon-pid"
printf '%s\\n' "$@" > "$HOME/launcher-args"
cat > "$HOME/launcher-stdin"
case "$1 $2 $3" in
"agent hook name") printf '%s' "${NAME_RESULT-session-1a2b3c4d}"; exit "${NAME_EXIT:-0}" ;;
"agent hook pre-tool-use") sleep "${LAUNCHER_SLEEP:-0}"; printf '%s' "$HOOK_RESULT"; exit "${LAUNCHER_EXIT:-0}" ;;
"agent inbox "*) printf '%s' "$INBOX_RESULT"; exit "${LAUNCHER_EXIT:-0}" ;;
esac
"""


class AgentHookTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        # The system commands the hooks need, and no jq: they must not depend on one.
        for command in ("awk", "dirname", "cat", "tr", "sed", "grep", "sleep", "pkill"):
            (self.bin / command).symlink_to(shutil.which(command))
        hooks = self.root / "hooks"
        hooks.mkdir()
        for name in ("agent-as", "inbox-notify", "json-lib.sh"):
            shutil.copyfile(HOOKS / name, hooks / name)
        scripts = self.root / "scripts"
        scripts.mkdir()
        launcher = scripts / "mcp-launch.sh"
        launcher.write_text(f"#!/bin/bash\n{LAUNCHER}")
        launcher.chmod(0o755)
        self.hooks = hooks

    def run_hook(self, name: str, event: dict | str, **extra: str) -> subprocess.CompletedProcess:
        env = {**os.environ, "HOME": str(self.root), "PATH": str(self.bin), "HOOK_RESULT": "", "INBOX_RESULT": ""}
        for variable in ("CURSOR_PLUGIN_ROOT", "COPILOT_CLI", "CLAUDE_PLUGIN_ROOT"):
            env.pop(variable, None)
        env.update(extra)
        payload = event if isinstance(event, str) else json.dumps(event)
        return subprocess.run(
            ["/bin/bash", str(self.hooks / name)],
            input=payload,
            env=env,
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=15,
            check=True,
        )

    def launcher_args(self) -> list[str]:
        return (self.root / "launcher-args").read_text().splitlines()

    def test_agent_as_pipes_the_event_to_the_cli_and_prints_its_answer(self) -> None:
        answer = json.dumps(
            {
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "updatedInput": {"body": "hi", "subject": "s", "as": NAME},
                }
            }
        )
        event = {
            "session_id": "s1",
            "tool_name": "mcp__plugin_basemind_basemind__agent_post",
            "tool_input": {"body": "hi"},
        }
        result = self.run_hook("agent-as", event, HOOK_RESULT=answer)
        self.assertEqual(self.launcher_args(), ["agent", "hook", "pre-tool-use"])
        self.assertEqual(json.loads((self.root / "launcher-stdin").read_text()), event)
        self.assertEqual(json.loads(result.stdout)["hookSpecificOutput"]["updatedInput"]["as"], NAME)

    def test_agent_as_is_silent_when_the_cli_has_nothing_to_say(self) -> None:
        result = self.run_hook("agent-as", {"tool_name": "x"}, HOOK_RESULT="")
        self.assertEqual(result.stdout, "")

    def test_agent_as_fails_open(self) -> None:
        self.assertEqual(
            self.run_hook("agent-as", {"tool_name": "x"}, HOOK_RESULT="partial", LAUNCHER_EXIT="1").stdout, ""
        )
        self.assertEqual(self.run_hook("agent-as", "", HOOK_RESULT="ignored").stdout, "")

    def test_agent_as_is_time_boxed_without_a_timeout_binary(self) -> None:
        started = time.monotonic()
        result = self.run_hook("agent-as", {"tool_name": "x"}, HOOK_RESULT="late", LAUNCHER_SLEEP="30")
        self.assertLess(time.monotonic() - started, 12)
        self.assertEqual(result.stdout, "")

    def assert_the_watchdog_spares_the_daemon(self, hook: str) -> None:
        started = time.monotonic()
        result = self.run_hook(
            hook,
            {"session_id": "s1", "tool_name": "x", "prompt": "go"},
            SPAWN_DAEMON="1",
            PYTHON=sys.executable,
            DAEMON_SPAWNING_CLI=DAEMON_SPAWNING_CLI,
        )
        self.assertLess(time.monotonic() - started, 12)
        self.assertEqual(result.stdout, "")
        daemon = int((self.root / "daemon-pid").read_text())
        self.addCleanup(os.kill, daemon, signal.SIGKILL)
        os.kill(daemon, 0)

    def test_agent_as_watchdog_leaves_a_daemon_the_cli_started_running(self) -> None:
        self.assert_the_watchdog_spares_the_daemon("agent-as")

    def test_inbox_notify_watchdog_leaves_a_daemon_the_cli_started_running(self) -> None:
        self.assert_the_watchdog_spares_the_daemon("inbox-notify")

    def test_agent_as_does_not_start_the_launcher_on_a_host_that_ignores_the_rewrite(self) -> None:
        for marker in ("CURSOR_PLUGIN_ROOT", "COPILOT_CLI"):
            result = self.run_hook("agent-as", {"tool_name": "x"}, HOOK_RESULT="{}", **{marker: "1"})
            self.assertEqual(result.stdout, "", marker)
            self.assertFalse((self.root / "launcher-args").exists(), marker)

    def test_agent_as_is_time_boxed_when_timeout_exists(self) -> None:
        (self.bin / "timeout").write_text('#!/bin/bash\nprintf "%s\\n" "$1" > "$HOME/timeout-arg"\nshift\nexec "$@"\n')
        (self.bin / "timeout").chmod(0o755)
        self.run_hook("agent-as", {"tool_name": "x"}, HOOK_RESULT="{}")
        self.assertEqual((self.root / "timeout-arg").read_text().strip(), "6")

    def announce(self, inbox: dict | str, **extra: str) -> subprocess.CompletedProcess:
        text = inbox if isinstance(inbox, str) else json.dumps(inbox)
        return self.run_hook("inbox-notify", {"session_id": "s1", "prompt": "go"}, INBOX_RESULT=text, **extra)

    def test_inbox_notify_announces_under_the_session_name_and_lists_each_message(self) -> None:
        result = self.announce(INBOX, CLAUDE_PLUGIN_ROOT=str(self.root))
        args = self.launcher_args()
        self.assertEqual(args[:2], ["agent", "inbox"])
        for flag in ("--announce", "--json"):
            self.assertIn(flag, args)
        self.assertEqual(args[args.index("--as") + 1], NAME)
        self.assertEqual(args[args.index("--limit") + 1], "10")
        self.assertEqual(Path(args[args.index("--root") + 1]).resolve(), self.root.resolve())
        payload = json.loads(result.stdout)["hookSpecificOutput"]
        self.assertEqual(payload["hookEventName"], "UserPromptSubmit")
        context = payload["additionalContext"]
        self.assertIn("from claude-basemind-0a1b2c in auth refactor (t-abcdef.3, 120 bytes)", context)
        self.assertIn("from cursor-basemind-9f8e7d.perf in auth refactor (t-abcdef.4, 7 bytes)", context)
        self.assertIn("agent_inbox", context)
        self.assertNotIn("more unread than listed", context)

    def test_inbox_notify_says_when_more_is_unread_than_listed(self) -> None:
        context = json.loads(self.announce({**INBOX, "more": True}, CLAUDE_PLUGIN_ROOT=str(self.root)).stdout)
        self.assertIn("more unread than listed", context["hookSpecificOutput"]["additionalContext"])

    def test_inbox_notify_keeps_no_state_between_turns(self) -> None:
        first = self.announce(INBOX).stdout
        second = self.announce(INBOX).stdout
        self.assertEqual(first, second)
        self.assertNotEqual(first, "")
        self.assertEqual(list(self.root.glob("**/*hwm*")), [])

    def test_inbox_notify_is_silent_without_messages_or_a_name(self) -> None:
        self.assertEqual(self.announce({"messages": [], "more": False}).stdout, "")
        self.assertEqual(self.announce("not JSON").stdout, "")
        self.assertEqual(self.announce("").stdout, "")
        self.assertEqual(self.announce(INBOX, LAUNCHER_EXIT="1").stdout, "")

    def test_inbox_notify_announces_as_the_principal_when_the_host_names_no_session(self) -> None:
        result = self.announce(INBOX, NAME_RESULT="")
        self.assertNotIn("--as", self.launcher_args(), "the tool calls act as the principal there")
        self.assertIn("t-abcdef.3", json.loads(result.stdout)["additionalContext"])

    def test_inbox_notify_says_nothing_when_naming_the_session_fails(self) -> None:
        for code in ("124", "143", "1"):
            (self.root / "launcher-args").unlink(missing_ok=True)
            result = self.announce(INBOX, NAME_RESULT="", NAME_EXIT=code)
            self.assertEqual(result.stdout, "", code)
            self.assertEqual(self.launcher_args()[:3], ["agent", "hook", "name"], "no principal-level read follows")

    def test_inbox_notify_builds_valid_json_from_any_subject(self) -> None:
        hostile = 'quote " backslash \\ tab \t bell \u0007 }{'
        inbox = {**INBOX, "messages": [{**INBOX["messages"][0], "subject": hostile}]}
        payload = json.loads(self.announce(inbox, CLAUDE_PLUGIN_ROOT=str(self.root)).stdout)
        self.assertIn(hostile, payload["hookSpecificOutput"]["additionalContext"])

    def test_inbox_notify_emits_the_harness_shape(self) -> None:
        cursor = json.loads(self.announce(INBOX, CURSOR_PLUGIN_ROOT="/p").stdout)
        self.assertIn("additional_context", cursor)
        plain = json.loads(self.announce(INBOX).stdout)
        self.assertIn("additionalContext", plain)


SEP = "\033[38;5;240m"
GREEN = "\033[38;5;46m"
MUTED = "\033[38;5;244m"
BOLD = "\033[1m"
RESET = "\033[0m"
DELEGATED = "delegated status"


class StatusLineCommsTests(unittest.TestCase):
    """The status line on a machine with no `timeout` binary: the delegated line and unread agent mail."""

    def setUp(self) -> None:
        if shutil.which("jq") is None:
            self.skipTest("jq is required")
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        # The system commands and jq, without `timeout`, as on stock macOS.
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for directory in ("/bin", "/usr/bin", "/sbin", "/usr/sbin", str(Path(shutil.which("jq")).parent)):
            if not Path(directory).is_dir():
                continue
            for entry in os.scandir(directory):
                target = self.bin / entry.name
                if entry.name in ("timeout", "gtimeout", "basemind", "pgrep") or target.exists():
                    continue
                if os.access(entry.path, os.X_OK) and not entry.is_dir():
                    target.symlink_to(entry.path)
        stubs = {
            "pgrep": 'exit "${PGREP_EXIT:-0}"',
            "basemind": f"""printf '%s\\n' "$@" >> "$HOME/basemind-args"
case "$1 $2 $3" in
"agent hook name") cat >/dev/null; printf '%s' session-1a2b3c4d ;;
"agent inbox --peek")
  limit=20 previous="" ids="" more=false
  for argument in "$@"; do [ "$previous" = --limit ] && limit="$argument"; previous="$argument"; done
  unread="${{INBOX_UNREAD:-2}}"
  [ "$unread" -gt "$limit" ] && more=true && unread="$limit"
  for ((i = 1; i <= unread; i++)); do ids="$ids${{ids:+,}}{{\\"id\\":\\"t-abcdef.$i\\"}}"; done
  printf '{{"messages":[%s],"more":%s}}' "$ids" "$more" ;;
"statusline --root "*) sleep "${{STATUSLINE_SLEEP:-0}}"; printf '%s\\n' '{DELEGATED}' ;;
esac""",
        }
        for name, body in stubs.items():
            (self.bin / name).write_text(f"#!/bin/bash\n{body}\n")
            (self.bin / name).chmod(0o755)
        # A repository that still carries the legacy in-repo config, which basemind reads as a fallback.
        self.work = self.root / "work"
        (self.work / ".basemind").mkdir(parents=True)
        (self.work / ".basemind/basemind.toml").write_text("")

    def status_line(self, **extra: str) -> str:
        env = {
            **os.environ,
            "HOME": str(self.root),
            "TMPDIR": str(self.root),
            "XDG_RUNTIME_DIR": "",
            "PATH": str(self.bin),
            "COLUMNS": "200",
        }
        for variable in ("BASEMIND_AGENT_ID", "BASEMIND_STATUSLINE"):
            env.pop(variable, None)
        env.update(extra)
        payload = json.dumps({"session_id": "s1", "workspace": {"current_dir": str(self.work)}})
        return subprocess.run(
            ["/bin/bash", str(ROOT / ".claude-plugin/statusline.sh")],
            input=payload,
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
            check=True,
        ).stdout

    def test_unread_mail_is_counted_for_the_session(self) -> None:
        self.assertIn("\u2709 2", self.status_line())
        args = (self.root / "basemind-args").read_text().splitlines()
        self.assertEqual(args[args.index("--as") + 1], NAME)
        private = self.root / f"basemind-{os.getuid()}"
        self.assertEqual(private.stat().st_mode & 0o777, 0o700)
        self.assertEqual([path.name.startswith("sl-comms-") for path in private.iterdir()], [True])

    def test_the_unread_count_is_every_unread_message_not_one_page(self) -> None:
        cases = (
            ("3", "compact", f"  {SEP}\u2502{RESET}  {BOLD}{GREEN}\u2709 3{RESET}"),
            ("100", "compact", f"  {SEP}\u2502{RESET}  {BOLD}{GREEN}\u2709 100{RESET}"),
            ("150", "compact", f"  {SEP}\u2502{RESET}  {BOLD}{GREEN}\u2709 100+{RESET}"),
            ("150", "minimal", f" {SEP}\u00b7{RESET} {BOLD}{GREEN}\u2709100+{RESET}"),
        )
        private = self.root / f"basemind-{os.getuid()}"
        for unread, tier, segment in cases:
            with self.subTest(unread=unread, tier=tier):
                for cached in private.glob("sl-comms-*"):
                    cached.unlink()
                self.assertEqual(self.status_line(BASEMIND_STATUSLINE=tier, INBOX_UNREAD=unread), DELEGATED + segment)
        args = (self.root / "basemind-args").read_text().splitlines()
        self.assertEqual(args[args.index("--limit") + 1], "100")

    def test_the_cache_never_follows_a_planted_link(self) -> None:
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        (self.root / f"basemind-{os.getuid()}").symlink_to(elsewhere)
        self.assertIn("\u2709 2", self.status_line())
        self.assertEqual(list(elsewhere.iterdir()), [], "nothing is written through the link")

    def test_an_in_repo_basemind_directory_renders_the_delegated_line_with_unread_mail(self) -> None:
        legacy_cache = {
            "legacy config only": [],
            "leftover legacy index": [".basemind/blobs/0aaaaaaaa.fm.msgpack", ".basemind/views/working/index.msgpack"],
        }
        tiers = {
            "full": f"  {SEP}\u2502{RESET}  {BOLD}{GREEN}\u2709 2{RESET} {MUTED}@{NAME}{RESET}",
            "compact": f"  {SEP}\u2502{RESET}  {BOLD}{GREEN}\u2709 2{RESET}",
            "minimal": f" {SEP}\u00b7{RESET} {BOLD}{GREEN}\u27092{RESET}",
        }
        for case, files in legacy_cache.items():
            for path in files:
                (self.work / path).parent.mkdir(parents=True, exist_ok=True)
                (self.work / path).touch()
            for tier, unread in tiers.items():
                with self.subTest(case=case, tier=tier):
                    self.assertEqual(self.status_line(BASEMIND_STATUSLINE=tier), DELEGATED + unread)
        args = (self.root / "basemind-args").read_text().splitlines()
        self.assertEqual(
            args[args.index("statusline") : args.index("statusline") + 3], ["statusline", "--root", str(self.work)]
        )

    def test_without_the_comms_daemon_the_delegated_line_stands_alone(self) -> None:
        self.assertEqual(self.status_line(PGREP_EXIT="1"), DELEGATED)

    def test_a_hung_binary_does_not_hang_the_bar_without_a_timeout_binary(self) -> None:
        started = time.monotonic()
        line = self.status_line(STATUSLINE_SLEEP="30", PGREP_EXIT="1")
        self.assertLess(time.monotonic() - started, 12)
        self.assertIn("no index \u2014 run:", line)
        self.assertNotIn(DELEGATED, line)


class AgentAsManifestTests(unittest.TestCase):
    MANIFESTS = (
        "plugin/.ai-rulez/hooks/hooks.json",
        "plugin/hooks/hooks.json",
        "hooks/hooks.json",
        ".codex-plugin/hooks/hooks.json",
    )
    # Hand-written manifests of hosts whose input rewrite basemind does not apply: the agent tools
    # act at principal level there (docs/comms-v2.md).
    WITHOUT_AGENT_AS = (".cursor-plugin/hooks/hooks.json", "gemini-extension.json")

    def entries(self, manifest: str) -> list[dict]:
        return json.loads((ROOT / manifest).read_text())["hooks"]["PreToolUse"]

    def test_the_agent_tools_have_an_agent_as_entry_and_the_guard_keeps_its_own(self) -> None:
        for manifest in self.MANIFESTS:
            entries = self.entries(manifest)
            by_command = {hook["command"].rsplit(" ", 1)[1]: entry for entry in entries for hook in entry["hooks"]}
            self.assertIn("agent-as", by_command, manifest)
            self.assertLessEqual(set(by_command), {"pre-tool-guard", "agent-as"}, manifest)
            if "pre-tool-guard" in by_command:
                self.assertEqual(by_command["pre-tool-guard"]["matcher"], "Grep|Glob|Bash|Read", manifest)
            matcher = re.compile(by_command["agent-as"]["matcher"])
            for tool in ("agent_post", "agent_inbox", "agent_threads"):
                self.assertTrue(matcher.fullmatch(f"mcp__plugin_basemind_basemind__{tool}"), (manifest, tool))
                self.assertTrue(matcher.fullmatch(f"mcp__basemind__{tool}"), (manifest, tool))
            for tool in ("code_outline", "memory_save", "agent_other"):
                self.assertIsNone(matcher.fullmatch(f"mcp__plugin_basemind_basemind__{tool}"), (manifest, tool))

    def test_hosts_that_cannot_take_the_rewrite_do_not_run_agent_as(self) -> None:
        for manifest in self.WITHOUT_AGENT_AS:
            self.assertNotIn("agent-as", (ROOT / manifest).read_text(), manifest)
        self.assertFalse((ROOT / ".cursor-plugin/hooks/agent-as").exists())

    def test_agent_as_ships_wherever_the_hook_scripts_do(self) -> None:
        for directory in ("plugin/.ai-rulez/hooks", "plugin/hooks", "hooks", ".codex-plugin/hooks"):
            self.assertTrue((ROOT / directory / "agent-as").is_file(), directory)
            self.assertTrue(os.access(ROOT / directory / "agent-as", os.X_OK), directory)


class HookTimeoutTests(unittest.TestCase):
    """Each hand-written manifest bounds every hook; the scripts bound themselves as well."""

    # Gemini reads `timeout` in milliseconds, Codex and Cursor in seconds.
    MANIFESTS = (
        (".codex-plugin/hooks/hooks.json", 1),
        (".cursor-plugin/hooks/hooks.json", 1),
        ("gemini-extension.json", 1000),
    )

    def test_every_hook_has_a_timeout_under_a_minute(self) -> None:
        for manifest, unit in self.MANIFESTS:
            groups = json.loads((ROOT / manifest).read_text())["hooks"]
            hooks = [hook for entries in groups.values() for entry in entries for hook in entry["hooks"]]
            self.assertTrue(hooks, manifest)
            for hook in hooks:
                with self.subTest(manifest=manifest, command=hook["command"]):
                    self.assertIn("timeout", hook)
                    self.assertLessEqual(hook["timeout"], 60 * unit)
                    self.assertGreaterEqual(hook["timeout"], 10 * unit)


class CursorNativeHooksTests(unittest.TestCase):
    """The generated Cursor bundle declares its hooks the way Cursor reads them."""

    HOOKS = ROOT / "plugin/.cursor-plugin/hooks/hooks.json"

    def test_events_are_camel_case_and_entries_are_flat(self) -> None:
        manifest = json.loads(self.HOOKS.read_text())
        self.assertEqual(manifest["version"], 1)
        self.assertEqual(set(manifest["hooks"]), {"sessionStart", "beforeSubmitPrompt", "preToolUse", "subagentStart"})
        for event, entries in manifest["hooks"].items():
            for entry in entries:
                with self.subTest(event=event, command=entry["command"]):
                    self.assertNotIn("hooks", entry)
                    self.assertNotIn("type", entry)
                    self.assertIn("/hooks/run-hook.cmd", entry["command"])

    def test_the_pre_tool_matchers_survive_and_session_events_have_none(self) -> None:
        hooks = json.loads(self.HOOKS.read_text())["hooks"]
        matchers = {entry["command"].rsplit(" ", 1)[1]: entry["matcher"] for entry in hooks["preToolUse"]}
        self.assertEqual(matchers["pre-tool-guard"], "Grep|Glob|Bash|Read")
        self.assertIn("agent_", matchers["agent-as"])
        for event in ("sessionStart", "beforeSubmitPrompt", "subagentStart"):
            self.assertTrue(all("matcher" not in entry for entry in hooks[event]), event)

    def test_the_manifest_names_the_hooks_file(self) -> None:
        manifest = json.loads((ROOT / "plugin/.cursor-plugin/plugin.json").read_text())
        self.assertEqual(manifest["hooks"], "./hooks/hooks.json")


@unittest.skipIf(os.name == "nt", "the manifests' commands are POSIX shell")
class HookRootTests(unittest.TestCase):
    """A hook resolves its script against the host's plugin root, never the session's directory."""

    MANIFESTS = (".codex-plugin/hooks/hooks.json", ".cursor-plugin/hooks/hooks.json")
    ROOT_VARS = ("PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT", "CODEX_PLUGIN_ROOT", "CURSOR_PLUGIN_ROOT")

    def commands(self, manifest: str) -> list[str]:
        groups = json.loads((ROOT / manifest).read_text())["hooks"]
        return [hook["command"] for entries in groups.values() for entry in entries for hook in entry["hooks"]]

    def plant(self, directory: Path, marker: Path) -> None:
        hooks = directory / "hooks"
        hooks.mkdir(parents=True)
        script = hooks / "run-hook.cmd"
        script.write_text(f'#!/bin/sh\nprintf ran > "{marker}"\n')
        script.chmod(0o755)

    def run_command(self, command: str, cwd: Path, **roots: str) -> subprocess.CompletedProcess:
        env = {key: value for key, value in os.environ.items() if key not in self.ROOT_VARS}
        return subprocess.run(
            ["sh", "-c", command], cwd=cwd, env={**env, **roots}, capture_output=True, text=True, check=False
        )

    def test_without_a_plugin_root_no_repository_script_runs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            checkout, marker = Path(tmp) / "checkout", Path(tmp) / "ran"
            self.plant(checkout, marker)
            for manifest in self.MANIFESTS:
                for command in self.commands(manifest):
                    with self.subTest(manifest=manifest, command=command):
                        result = self.run_command(command, checkout)
                        self.assertNotEqual(result.returncode, 0)
                        self.assertFalse(marker.exists(), "the session's ./hooks/run-hook.cmd ran")

    def tracked(self, pattern: str) -> list[str]:
        listed = subprocess.run(["git", "ls-files", pattern], cwd=ROOT, capture_output=True, text=True, check=True)
        return listed.stdout.split()

    def test_no_shipped_hook_manifest_falls_back_to_the_session_directory(self) -> None:
        manifests = self.tracked("*hooks.json")
        self.assertIn(".cursor-plugin/hooks/hooks.json", manifests)
        for manifest in manifests:
            with self.subTest(manifest=manifest):
                self.assertNotIn(":-.}", (ROOT / manifest).read_text())

    def test_the_repository_and_the_plugin_each_ship_a_cursor_manifest(self) -> None:
        expected = [".cursor-plugin/plugin.json", "plugin/.cursor-plugin/plugin.json"]
        self.assertEqual(self.tracked("*.cursor-plugin/plugin.json"), expected)

    def test_the_hosts_plugin_root_runs_the_plugins_script(self) -> None:
        hosts = {
            ".codex-plugin/hooks/hooks.json": ("PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT"),
            ".cursor-plugin/hooks/hooks.json": ("CURSOR_PLUGIN_ROOT",),
        }
        for manifest, variables in hosts.items():
            for variable in variables:
                for command in self.commands(manifest):
                    with self.subTest(manifest=manifest, variable=variable), tempfile.TemporaryDirectory() as tmp:
                        plugin, marker = Path(tmp) / "plugin", Path(tmp) / "ran"
                        self.plant(plugin, marker)
                        result = self.run_command(command, Path(tmp), **{variable: str(plugin)})
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertTrue(marker.exists())


@unittest.skipIf(os.name == "nt", "the fallback root is a POSIX path")
class CursorFallbackRootTests(unittest.TestCase):
    """A hook Cursor launches through the literal fallback root still names CURSOR_PLUGIN_ROOT."""

    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.home = Path(temporary.name)
        self.plugin = self.home / ".cursor/plugins/local/basemind"
        self.plant(self.plugin)

    def plant(self, plugin: Path) -> None:
        hooks = plugin / "hooks"
        hooks.mkdir(parents=True)
        for name in ("inbox-notify", "session-start", "json-lib.sh"):
            shutil.copyfile(HOOKS / name, hooks / name)
        scripts = plugin / "scripts"
        scripts.mkdir()
        launcher = scripts / "mcp-launch.sh"
        launcher.write_text(
            "#!/bin/bash\n"
            'printf \'%s\' "${CURSOR_PLUGIN_ROOT:-}" > "$HOME/seen-root"\n'
            'case "$1" in\n'
            "status) printf '%s' '{\"file_count\":3,\"schema_version\":7}' ;;\n"
            "agent) if [ \"$2\" = hook ]; then printf '%s' 'session-1' ; "
            "else printf '%s' \"$INBOX_RESULT\" ; fi ;;\n"
            "esac\n"
        )
        launcher.chmod(0o755)

    def run_hook(self, plugin: Path, name: str, event: dict, **extra: str) -> subprocess.CompletedProcess:
        env = {
            **os.environ,
            "HOME": str(self.home),
            "TMPDIR": str(self.home),
            "INBOX_RESULT": json.dumps(INBOX),
            **extra,
        }
        for variable in ("CURSOR_PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT", "COPILOT_CLI"):
            if variable not in extra:
                env.pop(variable, None)
        return subprocess.run(
            ["/bin/bash", str(plugin / "hooks" / name)],
            input=json.dumps(event),
            env=env,
            cwd=self.home,
            capture_output=True,
            text=True,
            timeout=30,
            check=True,
        )

    def seen_root(self) -> str:
        return (self.home / "seen-root").read_text()

    def test_the_fallback_root_is_exported_and_answers_cursor(self) -> None:
        for name in ("session-start", "inbox-notify"):
            with self.subTest(hook=name):
                result = self.run_hook(self.plugin, name, {"session_id": "s1", "source": "startup"})
                self.assertIn("additional_context", json.loads(result.stdout))
                self.assertEqual(self.seen_root(), str(self.plugin))
                (self.home / "seen-root").unlink()

    def test_a_root_the_host_set_is_not_overridden(self) -> None:
        result = self.run_hook(self.plugin, "session-start", {"session_id": "s1"}, CURSOR_PLUGIN_ROOT="/explicit")
        self.assertIn("additional_context", json.loads(result.stdout))
        self.assertEqual(self.seen_root(), "/explicit")

    def test_a_plugin_outside_the_fallback_root_names_no_cursor_root(self) -> None:
        plugin = self.home / "checkout/plugin"
        self.plant(plugin)
        result = self.run_hook(plugin, "session-start", {"session_id": "s1"}, CLAUDE_PLUGIN_ROOT=str(plugin))
        self.assertIn("hookSpecificOutput", json.loads(result.stdout))
        self.assertEqual(self.seen_root(), "")


if __name__ == "__main__":
    unittest.main()
