"""The signing-isolation gate: the key lives in the `sign` job and nowhere else."""

import importlib.util
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]


def load(name: str):
    path = SCRIPTS / f"{name}.py"
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


check = load("check_component_signing")

COMPLIANT = """\
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: cargo build --release
  sign:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - env:
          COMPONENT_SIGNING_KEY: ${{ secrets.COMPONENT_SIGNING_KEY }}
        run: |
          set -euo pipefail
          ALEF="$RUNNER_TEMP/alef/alef"
          "$ALEF" component sign
"""


class SigningIsolationTests(unittest.TestCase):
    def test_the_compliant_shape_passes(self):
        self.assertEqual(check.violations(COMPLIANT), [])

    def test_the_repository_workflow_passes(self):
        text = (SCRIPTS.parent / check.DEFAULT_WORKFLOW).read_text(encoding="utf-8")
        self.assertEqual(check.violations(text), [])

    def test_a_build_job_with_the_environment_is_refused(self):
        broken = COMPLIANT.replace(
            "  build:\n    runs-on: ubuntu-latest", "  build:\n    runs-on: ubuntu-latest\n    environment: release"
        )
        found = check.violations(broken)
        self.assertTrue(any("environment:" in message and "`build`" in message for message in found), found)

    def test_a_build_job_naming_the_secret_is_refused(self):
        broken = COMPLIANT.replace(
            "      - run: cargo build --release",
            "      - env:\n          KEY: ${{ secrets.COMPONENT_SIGNING_KEY }}\n        run: cargo build --release",
        )
        found = check.violations(broken)
        self.assertTrue(any("COMPONENT_SIGNING_KEY" in message and "`build`" in message for message in found), found)

    def test_a_build_job_naming_the_key_id_is_refused(self):
        broken = COMPLIANT.replace(
            "      - run: cargo build --release", "      - run: echo ${{ vars.COMPONENT_SIGNING_KEY_ID }}"
        )
        found = check.violations(broken)
        self.assertTrue(any("COMPONENT_SIGNING_KEY_ID" in message for message in found), found)

    def test_the_sign_job_may_not_run_a_compiler(self):
        broken = COMPLIANT.replace('          "$ALEF" component sign', "          cargo build")
        found = check.violations(broken)
        self.assertTrue(
            any("not a reviewed signing command" in message and "cargo" in message for message in found), found
        )

    def test_the_sign_job_may_not_call_a_build_script(self):
        broken = COMPLIANT.replace(
            '          "$ALEF" component sign', "          scripts/build-component.sh resolver-python"
        )
        found = check.violations(broken)
        self.assertTrue(
            any("not a reviewed signing command" in message and "build-component" in message for message in found),
            found,
        )

    def test_a_workflow_level_environment_naming_the_key_is_refused(self):
        broken = COMPLIANT.replace(
            "jobs:",
            "env:\n  KEY: ${{ secrets.COMPONENT_SIGNING_KEY }}\n\njobs:",
        )
        found = check.violations(broken)
        self.assertTrue(
            any("workflow level" in message and "COMPONENT_SIGNING_KEY" in message for message in found), found
        )

    def test_a_flow_mapping_step_in_the_sign_job_is_refused(self):
        broken = COMPLIANT.replace(
            "      - env:\n          COMPONENT_SIGNING_KEY: ${{ secrets.COMPONENT_SIGNING_KEY }}\n        run: |",
            '      - {env: {COMPONENT_SIGNING_KEY: "${{ secrets.COMPONENT_SIGNING_KEY }}"}}\n      - run: |',
        )
        found = check.violations(broken)
        self.assertTrue(any("flow-mapping" in message for message in found), found)

    def test_a_job_header_with_a_trailing_comment_keeps_its_lines(self):
        broken = COMPLIANT.replace(
            "  build:\n",
            "  build:  # compiles the component\n    environment: release\n",
        )
        found = check.violations(broken)
        self.assertTrue(any("`build`" in message and "environment:" in message for message in found), found)

    def test_a_comment_before_a_command_does_not_hide_it(self):
        broken = COMPLIANT.replace(
            "          set -euo pipefail",
            "          # build first\n          cargo build\n          set -euo pipefail",
        )
        found = check.violations(broken)
        self.assertTrue(any("cargo build" in message for message in found), found)

    def test_a_workflow_without_the_sign_job_is_refused(self):
        broken = COMPLIANT.split("  sign:")[0]
        found = check.violations(broken)
        self.assertTrue(any("no `sign` job" in message for message in found), found)

    def test_a_sign_job_that_never_reads_the_secret_is_refused(self):
        broken = COMPLIANT.replace("          COMPONENT_SIGNING_KEY: ${{ secrets.COMPONENT_SIGNING_KEY }}\n", "")
        found = check.violations(broken)
        self.assertTrue(any("never reads" in message for message in found), found)


if __name__ == "__main__":
    unittest.main()
